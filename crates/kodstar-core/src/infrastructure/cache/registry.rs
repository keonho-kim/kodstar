// Purpose: 여러 프로젝트의 캐시 관리에만 필요한 공용 위치 목록을 유지한다.
// Pattern: Storage Adapter.
// Usage: init·이동 시 위치를 기록하고 전역 캐시 목록과 GC에서만 열거한다.
// Related: crates/kodstar-core/src/infrastructure/cache/catalog.rs, crates/kodstar-core/src/infrastructure/project/storage.rs.

use super::{CacheStore, inspection, paths};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use rusqlite::{Connection, OpenFlags, params};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Access {
    List,
    Maintenance,
    Register,
}
pub(crate) fn open(store: &CacheStore, access: Access) -> Result<Connection> {
    let writable = access == Access::Register;
    let path = store.home.join("projects.sqlite");
    inspection::verify_files(
        &store.home,
        &[
            "projects.sqlite",
            "projects.sqlite-journal",
            "projects.sqlite-wal",
            "projects.sqlite-shm",
        ],
    )?;
    let flags = if writable {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let mut connection =
        Connection::open_with_flags(&path, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    match access {
        Access::List => crate::infrastructure::index::runtime::bind_wait(&mut connection)?,
        Access::Maintenance => connection.busy_timeout(std::time::Duration::ZERO)?,
        // Only a short grace period for other initializers. Contention on
        // this optional catalog must never exhaust the project's lock budget.
        Access::Register => connection.busy_timeout(std::time::Duration::from_millis(50))?,
    }
    connection.set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH, 65536)?;
    connection.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA cache_size=-256;")?;
    let version: u32 = connection.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if writable && version == 0 {
        let transaction = rusqlite::Transaction::new_unchecked(
            &connection,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let version: u32 = transaction.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version == 0 {
            let occupied: bool =
                transaction.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
                    r.get(0)
                })?;
            if occupied {
                return Err(Error::operation(
                    "unrecognized project registry was preserved",
                ));
            }
            transaction.execute_batch("CREATE TABLE projects(root BLOB PRIMARY KEY, identity TEXT NOT NULL); PRAGMA application_id=1263752274; PRAGMA user_version=1;")?;
        }
        transaction.commit()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                .map_err(|e| Error::io("protect project registry", &path, e))?;
        }
    }
    let application: u32 = connection.pragma_query_value(None, "application_id", |r| r.get(0))?;
    let version: u32 = connection.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version != 1 || application != 1263752274 {
        return Err(Error::operation(
            "unsupported project registry; data was preserved",
        ));
    }
    Ok(connection)
}

/// Only global listing and GC consult this address book. A row never
/// authorizes access without a matching local marker and directory identity.
pub(super) fn visit_projects(
    store: &CacheStore,
    auto: bool,
    start: Option<i64>,
    cancel: &Cancellation,
    mut visit: impl FnMut(PathBuf, String) -> Result<bool>,
) -> Result<Option<i64>> {
    if !store
        .home
        .join("projects.sqlite")
        .try_exists()
        .map_err(|e| Error::io("inspect shared catalog", &store.home, e))?
    {
        return Ok(None);
    }
    let db = open(
        store,
        if auto {
            Access::Maintenance
        } else {
            Access::List
        },
    )?;
    // Close each SQLite cursor before touching project files. A slow
    // filesystem must not hold up registration of unrelated projects.
    const PAGE: usize = 32;
    let mut query = db.prepare(
        "SELECT rowid,root,identity FROM projects WHERE rowid > ?1 ORDER BY rowid LIMIT ?2",
    )?;
    let mut after = start.unwrap_or(0);
    let mut batch = Vec::with_capacity(PAGE);
    loop {
        cancel.check()?;
        {
            let mut rows = query.query(params![after, PAGE])?;
            while let Some(row) = rows.next()? {
                let root = paths::path_from_bytes(
                    row.get_ref(1)?.as_blob().map_err(rusqlite::Error::from)?,
                )?;
                batch.push((row.get::<_, i64>(0)?, root, row.get::<_, String>(2)?));
            }
        }
        let more = batch.len() == PAGE;
        for (id, root, identity) in batch.drain(..) {
            cancel.check()?;
            if !visit(root, identity)? {
                return Ok(Some(after));
            }
            after = id;
        }
        if !more {
            return Ok(None);
        }
    }
}

pub(crate) fn register(
    store: &CacheStore,
    root: &Path,
    identity: &str,
    previous: Option<&[u8]>,
) -> Result<()> {
    let connection = open(store, Access::Register)?;
    if previous.is_none()
        && connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE root=?1 AND identity=?2)",
            params![root.as_os_str().as_encoded_bytes(), identity],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Ok(());
    }
    let tx = connection.unchecked_transaction()?;
    if let Some(prior) = previous {
        tx.execute(
            "DELETE FROM projects WHERE root=?1 AND identity=?2",
            params![prior, identity],
        )?;
    }
    tx.execute(
        "INSERT INTO projects(root,identity) VALUES(?1,?2)
         ON CONFLICT(root) DO UPDATE SET identity=excluded.identity WHERE identity<>excluded.identity",
        params![root.as_os_str().as_encoded_bytes(),identity],
    )?;
    tx.commit()?;
    Ok(())
}

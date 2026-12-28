// Purpose: 실행과 제거의 lease 및 캐시와 독립된 프로젝트 등록부.
// Pattern: Resource Adapter.
// Usage: 공통 실행기와 제거 use case가 호출.
// Related: crates/kodstar-core/src/application/installation.rs, crates/kodstar-core/src/infrastructure/installation/removal.rs.

pub(crate) mod removal;

use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use crate::infrastructure::cache::{CacheStore, locks::FileLock, paths};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(crate) fn lease(
    store: &CacheStore,
    create: bool,
    cancel: &Cancellation,
) -> Result<Option<FileLock>> {
    if !create
        && !store
            .home
            .try_exists()
            .map_err(|e| Error::io("inspect installation", &store.home, e))?
    {
        return Ok(None);
    }
    store.ensure_home()?;
    Ok(Some(FileLock::acquire(
        &store.home.join("installation.lock"),
        true,
        cancel,
    )?))
}

fn registry(store: &CacheStore, registration: Option<(&Path, &str)>) -> Result<Connection> {
    let path = store.home.join("projects.sqlite");
    if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file() || m.file_type().is_symlink()) {
        return Err(Error::operation("project registry must be a regular file"));
    }
    let journal = store.home.join("projects.sqlite-journal");
    if fs::symlink_metadata(&journal).is_ok_and(|m| !m.is_file() || m.file_type().is_symlink()) {
        return Err(Error::operation(
            "project registry journal must be a regular file",
        ));
    }
    let flags = if registration.is_some() {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let mut connection = Connection::open_with_flags(&path, flags)?;
    crate::infrastructure::index::runtime::bind_wait(&mut connection)?;
    connection.set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH, 65536)?;
    connection.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA cache_size=-256;")?;
    let version: u32 = connection.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if let Some((root, identity)) = registration
        && version == 0
    {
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
            // Publish the initial registration with the schema in one durable commit.
            transaction.execute(
                "INSERT INTO projects(root,identity) VALUES(?1,?2)",
                params![paths::path_bytes(root), identity],
            )?;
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

pub(crate) fn registered(store: &CacheStore, root: &Path, identity: &str) -> Result<bool> {
    if !store.home.join("projects.sqlite").is_file() {
        return Ok(false);
    }
    let connection = registry(store, None)?;
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE root=?1 AND identity=?2)",
        params![paths::path_bytes(root), identity],
        |row| row.get(0),
    )?)
}

pub(crate) fn locate(
    store: &CacheStore,
    cwd: &Path,
    cancel: &Cancellation,
) -> Result<Option<(PathBuf, String)>> {
    if !store.home.join("projects.sqlite").is_file() {
        return Ok(None);
    }
    let connection = registry(store, None)?;
    let mut statement = connection.prepare("SELECT identity FROM projects WHERE root=?1")?;
    for root in cwd.ancestors() {
        cancel.check()?;
        if let Some(identity) = statement
            .query_row([paths::path_bytes(root)], |row| row.get::<_, String>(0))
            .optional()?
        {
            return Ok(Some((root.to_path_buf(), identity)));
        }
    }
    Ok(None)
}

pub(crate) fn project_identity(root: &Path) -> Result<String> {
    let metadata =
        fs::symlink_metadata(root).map_err(|error| Error::io("inspect project", root, error))?;
    directory_identity(&metadata)
}

pub(crate) fn directory_identity(metadata: &fs::Metadata) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    if !metadata.is_dir() {
        return Err(Error::operation("project is no longer a directory"));
    }
    Ok(format!("{}:{}", metadata.dev(), metadata.ino()))
}

pub(crate) fn register(store: &CacheStore, root: &Path, identity: &str) -> Result<()> {
    let connection = registry(store, Some((root, identity)))?;
    connection.execute(
        "INSERT INTO projects(root,identity) VALUES(?1,?2)
         ON CONFLICT(root) DO UPDATE SET identity=excluded.identity WHERE identity<>excluded.identity",
        params![paths::path_bytes(root),identity],
    )?;
    Ok(())
}

// Purpose: 현재 소스의 경로·메타데이터·해시만 보관하고 worker별 읽기 시점을 고정.
// Pattern: Snapshot Reader.
// Usage: 갱신 중인 분석은 토큰을 고정하고 문서 조회는 인덱스의 해시로 원본을 검증한다.
// Related: crates/kodstar-core/src/infrastructure/inventory/refresh.rs, crates/kodstar-core/src/infrastructure/inventory/inputs/mod.rs.

pub(crate) mod inputs;
mod listing;
pub(crate) mod paths;
mod refresh;
mod source;
#[cfg(test)]
mod tests;

use crate::application::workspace::settings::Settings;
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use crate::infrastructure::index;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::{
    fs::{self, File},
    ops::Deref,
    path::{Path, PathBuf},
};

pub(crate) const CACHE_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const SNAPSHOT_CACHE_BYTES: usize = 2 * 1024 * 1024;
const APPLICATION: u32 = 0x4b534956;
const VERSION: u32 = 1;

#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    database: PathBuf,
    root: PathBuf,
    token: String,
}

/// One pinned SQLite read transaction and a directory handle for the same root.
pub(crate) struct View {
    connection: Connection,
    root: File,
}

impl Deref for View {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.connection
    }
}

impl View {
    // Discovery moves the pinned transaction to a worker with its own
    // cancellation scope after selection has completed on the writer.
    pub(crate) fn bind_scanner(&mut self) -> Result<()> {
        index::runtime::bind_wait(&mut self.connection)
    }
}

impl Snapshot {
    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    pub(crate) fn open(&self, cancel: &Cancellation) -> Result<View> {
        cancel.check()?;
        let (root, identity) = source::root(&self.root)?;
        let mut connection = connect(&self.database, false)?;
        let token = cancel.clone();
        connection.progress_handler(10_000, Some(move || token.is_cancelled()))?;
        connection.execute_batch("BEGIN")?;
        let valid: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM manifest WHERE singleton=1 AND token=?1 AND root=?2)",
            rusqlite::params![self.token, identity],
            |row| row.get(0),
        )?;
        if !valid {
            return Err(Error::operation(
                "source inventory changed; refresh the project",
            ));
        }
        Ok(View { connection, root })
    }
}

pub(crate) fn refresh(
    root: &Path,
    cache_home: &Path,
    cache_dir: &Path,
    settings: &Settings,
    verify: bool,
    cancel: &Cancellation,
) -> Result<Snapshot> {
    cancel.check()?;
    let (directory, identity) = source::root(root)?;
    let mut connection = connect(&cache_dir.join("inventory.sqlite"), true)?;
    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    // Optional listing hints are independent of the v1 file inventory. Bind
    // them to its token so older writers cannot leave a usable stale hint.
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS snapshot_walk(singleton INTEGER PRIMARY KEY CHECK(singleton=1),
         dirs BLOB NOT NULL,digest BLOB NOT NULL,owner TEXT)",
    )?;
    let previous: Option<String> = tx
        .query_row(
            "SELECT token FROM manifest WHERE singleton=1 AND root=?1",
            [identity],
            |row| row.get(0),
        )
        .optional()?;
    if previous.is_none() {
        tx.execute_batch(
            "DELETE FROM snapshot_files; DELETE FROM snapshot_changes; DELETE FROM snapshot_walk;",
        )?;
    }
    let changed = refresh::scan(&tx, &directory, root, cache_home, settings, verify, cancel)?;
    if source::root(root)?.1 != identity {
        return Err(Error::operation("project directory changed during scan"));
    }
    let token = match previous {
        Some(token) if !changed => token,
        _ => tx.query_row(
            "INSERT OR REPLACE INTO manifest(singleton,root,token,prior)
             VALUES(1,?1,lower(hex(randomblob(16))),?2) RETURNING token",
            rusqlite::params![identity, previous],
            |row| row.get(0),
        )?,
    };
    tx.execute(
        "UPDATE snapshot_walk SET owner=?1 WHERE singleton=1 AND owner IS NOT ?1",
        [&token],
    )?;
    cancel.check()?;
    tx.commit()?;
    Ok(Snapshot {
        database: cache_dir.join("inventory.sqlite"),
        root: root.to_owned(),
        token,
    })
}

/// Resolve links against the pinned index even if a later scan has already
/// committed another inventory. Never return bytes from a different version.
pub(crate) struct Documents(File);

impl Documents {
    pub(crate) fn open(path: &Path, identity: &str) -> Result<Self> {
        let (directory, _) = source::root(path)?;
        let meta = directory
            .metadata()
            .map_err(|e| Error::io("inspect project", path, e))?;
        if crate::infrastructure::installation::directory_identity(&meta)? != identity {
            return Err(Error::operation(
                "project directory changed while resolving documentation",
            ));
        }
        Ok(Self(directory))
    }

    pub(crate) fn read(
        &self,
        path: &Path,
        size: usize,
        expected: [u8; 32],
        cancel: &Cancellation,
    ) -> Result<Option<Vec<u8>>> {
        match source::read(&self.0, path, size as u64, None, size, cancel) {
            Ok((hash, bytes)) => Ok((hash == expected).then_some(bytes)),
            Err(e) if e.kind == crate::domain::diagnostics::ErrorKind::Operation => Ok(None),
            Err(e) => Err(e),
        }
    }
}

fn connect(path: &Path, write: bool) -> Result<Connection> {
    for name in [
        "inventory.sqlite",
        "inventory.sqlite-wal",
        "inventory.sqlite-shm",
        "inventory.sqlite-journal",
    ] {
        let file = path.with_file_name(name);
        match fs::symlink_metadata(&file) {
            Ok(m) if !m.is_file() => {
                return Err(Error::operation("inventory storage must be a regular file"));
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(Error::io("inspect inventory", &file, e));
            }
            _ => {}
        }
    }
    let flags = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    // System temp roots can be aliases (e.g. /var on macOS). The cache lease
    // has already checked its directory; SQLite must still reject file symlinks.
    let directory = path
        .parent()
        .ok_or_else(|| Error::operation("missing inventory directory"))?;
    let database = directory
        .canonicalize()
        .map_err(|e| Error::io("resolve inventory directory", directory, e))?
        .join("inventory.sqlite");
    let mut connection =
        Connection::open_with_flags(database, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    index::runtime::bind_wait(&mut connection)?;
    connection.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA temp_store=FILE;")?;
    let kib = if write {
        CACHE_BYTES
    } else {
        SNAPSHOT_CACHE_BYTES
    } as i64
        / 1024;
    connection.pragma_update(Some("main"), "cache_size", -(kib * 3 / 4))?;
    connection.pragma_update(Some("temp"), "cache_size", -(kib / 4))?;
    connection.set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH, 256 * 1024)?;
    let version: u32 = connection.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let app: u32 = connection.pragma_query_value(None, "application_id", |r| r.get(0))?;
    if write
        && (version, app) == (0, 0)
        && connection.query_row("SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
            r.get::<_, bool>(0)
        })?
    {
        connection.execute_batch("PRAGMA journal_mode=WAL")?;
        let tx = connection.transaction()?;
        tx.execute_batch(
            "CREATE TABLE manifest(singleton INTEGER PRIMARY KEY CHECK(singleton=1),root BLOB NOT NULL,token TEXT NOT NULL,prior TEXT);
             CREATE TABLE snapshot_files(path BLOB PRIMARY KEY,stamp BLOB NOT NULL,size INTEGER NOT NULL,hash BLOB NOT NULL) WITHOUT ROWID;
             CREATE TABLE snapshot_changes(path BLOB PRIMARY KEY,kind INTEGER NOT NULL CHECK(kind IN (-1,0,1))) WITHOUT ROWID;"
        )?;
        tx.pragma_update(None, "application_id", APPLICATION)?;
        tx.pragma_update(None, "user_version", VERSION)?;
        tx.commit()?;
    } else if (version, app) != (VERSION, APPLICATION) {
        return Err(Error::operation(
            "incompatible source inventory; run kodstar cache clean",
        ));
    }
    Ok(connection)
}

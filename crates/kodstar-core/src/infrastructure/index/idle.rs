// Purpose: 반복 조회 사이에 사용이 끝난 읽기 전용 연결 하나만 재사용.
// Pattern: Single-slot Pool.
// Usage: 엔진이 소유하고 프로젝트 캐시 사용권 안에서만 꺼내거나 돌려준다.
// Related: crates/kodstar-core/src/application/execution/context.rs, crates/kodstar-core/src/application/execution/commands.rs.

use crate::domain::diagnostics::Result;
use rusqlite::Connection;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Debug, PartialEq)]
pub(crate) struct Key {
    database: PathBuf,
    device: u64,
    inode: u64,
    budget: usize,
}

impl Key {
    fn read(path: &Path, budget: usize) -> Option<Self> {
        let m = path.symlink_metadata().ok()?;
        m.is_file().then(|| Self {
            database: path.to_owned(),
            device: m.dev(),
            inode: m.ino(),
            budget,
        })
    }
}

#[derive(Debug)]
struct Idle {
    key: Key,
    connection: Connection,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Readers(Arc<Mutex<Option<Idle>>>);

impl Readers {
    pub(crate) fn take(
        &self,
        database: &Path,
        root: &Path,
        budget: usize,
    ) -> Result<(Connection, Option<Key>)> {
        let key = Key::read(database, budget);
        let idle = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(reader) = idle
            && Some(&reader.key) == key.as_ref()
        {
            let c = reader.connection;
            // A cache may have been rebuilt between leases. Revalidate the
            // schema and root even when the directory and file still match.
            let version: u32 = c.pragma_query_value(None, "user_version", |r| r.get(0))?;
            let app: u32 = c.pragma_query_value(None, "application_id", |r| r.get(0))?;
            if version == super::STORAGE_VERSION
                && app == super::APPLICATION_ID
                && super::metadata::root(&c)? == super::path_bytes(root)
            {
                return Ok((c, key));
            }
        }
        let connection = super::open(database, root, false, budget)?;
        Ok((connection, key))
    }

    // Never pool a transaction, result, or lease. A concurrent request can open
    // its own connection without waiting for the current query to finish.
    pub(crate) fn put(&self, key: Key, connection: Connection) {
        if !connection.is_autocommit()
            || !matches!(connection.is_readonly(rusqlite::MAIN_DB), Ok(true))
        {
            return;
        }
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(Idle { key, connection });
        }
    }
}

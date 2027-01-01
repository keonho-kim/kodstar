// Purpose: Validate an unchanged capture concurrently without opening a SQLite writer.
// Pattern: Leased inventory reader.
// Usage: Metadata reads probe under a shared project lock before the normal writer election.
// Related: crates/kodstar-core/src/application/execution/context.rs, crates/kodstar-core/src/infrastructure/inventory/listing.rs.

use super::{APPLICATION, VERSION, connect, listing::Listing};
use crate::{
    Cancellation, Result,
    application::workspace::SelectedProject,
    infrastructure::{cache::inspection, filesystem, project::storage::ProjectCache},
};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

#[derive(Debug)]
struct Idle {
    path: PathBuf,
    inode: (u64, u64),
    db: Connection,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Probe(Arc<Mutex<Option<Idle>>>);

impl Probe {
    pub(crate) fn token(
        &self,
        cache: &ProjectCache,
        project: &SelectedProject,
        home: &Path,
        cancel: &Cancellation,
    ) -> Result<Option<String>> {
        let Some(listing) = Listing::new(&project.root, home, &project.settings.exclude) else {
            return Ok(None);
        };
        let Some(stat) = inspection::verify_files(&cache.directory, inspection::INVENTORY_FILES)?
        else {
            return Ok(None);
        };
        let path = cache.directory.join("inventory.sqlite");
        let inode = (stat.dev(), stat.ino());
        let idle = self.0.lock().unwrap_or_else(|p| p.into_inner()).take();
        let mut db = if let Some(idle) = idle.filter(|r| r.inode == inode && r.path == path) {
            idle.db
        } else {
            connect(&path, false)?
        };
        let tx = db.transaction()?;
        let version: u32 = tx
            .prepare_cached("PRAGMA main.user_version")?
            .query_row([], |r| r.get(0))?;
        let app: u32 = tx
            .prepare_cached("PRAGMA main.application_id")?
            .query_row([], |r| r.get(0))?;
        if version != VERSION || app != APPLICATION {
            return Ok(None);
        }
        let (directory, identity) = super::source::root(&project.root)?;
        let key: Option<String> = tx
            .prepare_cached(
                "SELECT token FROM manifest WHERE singleton=1 AND root=?1
             AND EXISTS(SELECT 1 FROM sqlite_schema WHERE name='snapshot_walk' AND type='table')",
            )?
            .query_row(params![identity], |r| r.get(0))
            .optional()?;
        let Some(key) = key else { return Ok(None) };
        if !listing
            .edits(
                &tx,
                &project.root,
                &directory,
                cancel,
                super::listing::Purpose::Validate,
            )?
            .is_some_and(|entries| entries.is_empty())
        {
            return Ok(None);
        }
        let current = directory
            .metadata()
            .map_err(|e| crate::Error::caused_by("verify inventory root", e))?;
        if filesystem::directory_identity(&current)? != project.identity {
            return Ok(None);
        }
        tx.commit()?;
        let mut slot = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if slot.is_none() {
            *slot = Some(Idle { path, inode, db });
        }
        Ok(Some(key))
    }
}

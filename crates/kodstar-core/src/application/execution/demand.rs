// Purpose: Answer scoped queries from the active first capture without publishing a partial index.
// Pattern: Scoped read lease.
// Usage: Initial analysis offers its pinned inventory; the request uses an isolated private database.
// Related: crates/kodstar-core/src/application/execution/context.rs, crates/kodstar-core/src/infrastructure/inventory/mod.rs.

use super::super::{analysis, workspace::SelectedProject};
use crate::{
    Cancellation, Engine, Error, Query, Result,
    infrastructure::{
        cache::paths::relative_source, index, inventory::Snapshot, project::storage::ProjectCache,
    },
};
use rusqlite::Connection;
use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

#[derive(Debug, Default)]
pub(in crate::application) struct Building(Mutex<HashMap<PathBuf, Arc<Capture>>>);

#[derive(Debug)]
struct Capture {
    snapshot: Snapshot,
    identity: String,
    settings: String,
    reading: AtomicBool,
}

pub(super) struct Offer<'a>(&'a Building, PathBuf);
impl Drop for Offer<'_> {
    fn drop(&mut self) {
        if let Ok(mut builds) = self.0.0.lock() {
            builds.remove(&self.1);
        }
    }
}
pub(super) struct Lease(Arc<Capture>);
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.reading.store(false, Ordering::Release);
    }
}
impl Building {
    pub(super) fn offer(&self, selected: &SelectedProject) -> Result<Offer<'_>> {
        let capture = Capture {
            identity: selected.identity.clone(),
            settings: selected.settings.fingerprint()?,
            snapshot: selected
                .snapshot
                .clone()
                .ok_or_else(|| Error::operation("missing active capture"))?,
            reading: AtomicBool::new(false),
        };
        self.0
            .lock()
            .map_err(|_| Error::operation("active capture unavailable"))?
            .insert(selected.root.clone(), Arc::new(capture));
        Ok(Offer(self, selected.root.clone()))
    }
    pub(super) fn claim(
        &self,
        selected: &mut SelectedProject,
        query: &Query,
    ) -> Result<Option<Lease>> {
        let Some(active) = self
            .0
            .lock()
            .map_err(|_| Error::operation("active capture unavailable"))?
            .get(&selected.root)
            .cloned()
        else {
            return Ok(None);
        };
        let (first, second) = match query {
            Query::Flow { selector }
            | Query::Related { selector }
            | Query::Deps { selector }
            | Query::Explain { selector } => (&selector.file, None),
            Query::Symbols { file } | Query::Files { file } => (file, None),
            Query::Path { from, to } => (&from.file, Some(&to.file)),
            _ => return Ok(None),
        };
        if active.identity != selected.identity
            || active.settings != selected.settings.fingerprint()?
        {
            return Ok(None);
        }
        let mut files = BTreeSet::new();
        for path in std::iter::once(first).chain(second) {
            files.insert(relative_source(&selected.root, &selected.cwd, path)?);
        }
        if active.reading.swap(true, Ordering::AcqRel) {
            return Ok(None);
        }
        let mut snapshot = active.snapshot.clone();
        snapshot.subset = Some(files);
        selected.snapshot = Some(snapshot);
        selected.auto_jobs = false;
        selected.settings.jobs = 1;
        Ok(Some(Lease(active)))
    }
}

pub(super) struct Preview {
    _lease: Lease,
    _directory: tempfile::TempDir,
    database: PathBuf,
}

impl Preview {
    pub(super) fn open(lease: Lease, selected: &SelectedProject) -> Result<(Self, Connection)> {
        let directory = tempfile::Builder::new()
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()
            .map_err(|e| Error::caused_by("create private query workspace", e))?;
        let database = directory
            .path()
            .canonicalize()
            .map_err(|e| Error::caused_by("resolve private query workspace", e))?
            .join("scope.sqlite");
        let conn = index::open(
            &database,
            &selected.root,
            true,
            selected.settings.db_cache_bytes.min(2 << 20),
        )?;
        Ok((
            Self {
                _lease: lease,
                _directory: directory,
                database,
            },
            conn,
        ))
    }

    pub(super) fn build(
        &self,
        engine: &Engine,
        selected: &mut SelectedProject,
        cache: &ProjectCache,
        conn: &mut Connection,
        cancel: &Cancellation,
    ) -> Result<()> {
        analysis::run(
            analysis::Session {
                selected,
                cache,
                memo: &engine.functions,
                started: Instant::now(),
                database: &self.database,
            },
            conn,
            false,
            cancel,
            &mut |_| Ok(()),
        )?;
        conn.execute_batch("BEGIN")?;
        Ok(())
    }
}

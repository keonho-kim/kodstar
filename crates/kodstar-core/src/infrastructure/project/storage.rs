// Purpose: Own a project lease and serialize writers without locking independent projects.
// Pattern: Resource Scope.
// Usage: Execution contexts and cache cleanup keep the marker open while accessing local data.
// Related: crates/kodstar-core/src/infrastructure/project/registration.rs, crates/kodstar-core/src/infrastructure/filesystem/locks.rs.

use super::{MARKER, directory, registration};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use crate::infrastructure::filesystem::{self, locks::FileLock};
use std::{
    fs::File,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) struct ProjectCache {
    pub directory: PathBuf,
    pub database: PathBuf,
    lease: FileLock,
    storage_identity: String,
    pub(crate) last_used: u64,
}

impl ProjectCache {
    pub(crate) fn verify_directory(&self, file: &File) -> Result<()> {
        self.verify()?;
        let metadata = file
            .metadata()
            .map_err(|e| Error::io("inspect cache directory", &self.directory, e))?;
        if filesystem::directory_identity(&metadata)? != self.storage_identity {
            return Err(Error::operation("cache directory changed before cleanup"));
        }
        Ok(())
    }

    pub(crate) fn acquire(
        root: &Path,
        identity: &str,
        initialized: bool,
        binding: Option<&super::Binding>,
        cancel: &Cancellation,
    ) -> Result<Self> {
        cancel.check()?;
        if !initialized {
            registration::initialize(root, identity)?;
        }
        let dir = directory(root);
        let lease = FileLock::existing(&dir.join(MARKER), true, Some(cancel))?
            .ok_or_else(|| Error::operation("project registration unavailable"))?;
        Self::validate(dir, identity, lease, binding)
    }

    pub(crate) fn try_lease(dir: PathBuf, identity: &str, shared: bool) -> Result<Option<Self>> {
        let Some(lease) = FileLock::existing(&dir.join(MARKER), shared, None)? else {
            return Ok(None);
        };
        Self::validate(dir, identity, lease, None).map(Some)
    }

    fn validate(
        directory: PathBuf,
        identity: &str,
        lease: FileLock,
        binding: Option<&super::Binding>,
    ) -> Result<Self> {
        let marker = directory.join(MARKER);
        let metadata = lease
            .file
            .metadata()
            .map_err(|e| Error::io("inspect project registration", &marker, e))?;
        let storage_identity = registration::validate(
            &lease.file,
            &marker,
            &directory,
            identity,
            &metadata,
            binding,
        )?;
        let last_used = metadata
            .modified()
            .map_err(|e| Error::io("read cache usage time", &marker, e))?
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        Ok(Self {
            database: directory.join("index.sqlite"),
            directory,
            lease,
            storage_identity,
            last_used,
        })
    }

    pub(crate) fn verify(&self) -> Result<()> {
        if filesystem::project_identity(&self.directory)? != self.storage_identity {
            return Err(Error::operation(
                "project storage changed during the operation",
            ));
        }
        self.lease.verify(&self.directory.join(MARKER))?;
        Ok(())
    }

    pub(crate) fn writer(&self, cancel: &Cancellation) -> Result<FileLock> {
        let writer = FileLock::acquire(&self.directory.join("writer.lock"), false, cancel)?;
        self.verify()?;
        Ok(writer)
    }

    pub(crate) fn touch(&mut self) -> Result<()> {
        let now = SystemTime::now();
        let stamp = now
            .duration_since(UNIX_EPOCH)
            .map_err(|e| Error::caused_by("read cache usage clock", e))?
            .as_secs();
        if self.last_used == stamp {
            return Ok(());
        }
        self.lease
            .file
            .set_modified(now)
            .map_err(|e| Error::io("record cache use", &self.directory, e))?;
        self.last_used = stamp;
        Ok(())
    }
}

// Purpose: 자동 GC 상태의 단일 실행 잠금·검증·원자적 파일 저장.
// Pattern: Filesystem Adapter.
// Usage: application maintenance가 상태 lease를 소유하고 진행을 기록.
// Related: crates/kodstar-core/src/application/maintenance.rs, crates/kodstar-core/src/infrastructure/filesystem/locks.rs.

use super::CacheStore;
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
    results::MaintenanceReport,
};
use crate::infrastructure::filesystem::locks::FileLock;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SavedState {
    schema_version: u32,
    pub policy_hash: String,
    // Resume by row id so the state file never contains project paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_after: Option<i64>,
    pub report: MaintenanceReport,
}
impl SavedState {
    pub(crate) fn new(policy_hash: String, report: MaintenanceReport) -> Self {
        Self {
            schema_version: 1,
            resume_after: None,
            policy_hash,
            report,
        }
    }
}

pub(crate) fn read(home: &Path) -> Result<Option<SavedState>> {
    let path = home.join("gc-state.json");
    let file = match File::options()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Error::io("open GC state", &path, error)),
    };
    let metadata = file
        .metadata()
        .map_err(|e| Error::io("inspect GC state", &path, e))?;
    // Atomic publication may have unlinked the previous state after open.
    if !metadata.is_file() || metadata.nlink() > 1 {
        return Err(Error::operation("GC state must be a private regular file"));
    }
    let mut bytes = Vec::with_capacity(metadata.len().min(65536) as usize + 1);
    file.take(65537)
        .read_to_end(&mut bytes)
        .map_err(|error| Error::io("read GC state", &path, error))?;
    if bytes.len() > 65536 {
        return Err(Error::operation(
            "GC state exceeds 64 KiB; inspect it before retrying",
        ));
    }
    let state: SavedState = serde_json::from_slice(&bytes).map_err(|error| {
        Error::private_input(
            crate::domain::diagnostics::ErrorKind::Operation,
            "invalid GC state; unknown data was preserved (input excerpt omitted)",
            error,
        )
    })?;
    if state.schema_version != 1 {
        return Err(Error::operation(
            "unsupported GC state version; inspect it before retrying",
        ));
    }
    Ok(Some(state))
}

pub(crate) struct StateLease {
    home: PathBuf,
    _lock: FileLock,
}
impl StateLease {
    pub(crate) fn acquire(store: &CacheStore, cancel: &Cancellation) -> Result<Option<Self>> {
        cancel.check()?;
        // The installation lease already validated the application home.
        Ok(
            FileLock::try_acquire(&store.home.join("gc.lock"), false)?.map(|lock| Self {
                home: store.home.clone(),
                _lock: lock,
            }),
        )
    }
    pub(crate) fn write(&self, state: &SavedState) -> Result<()> {
        let path = self.home.join("gc-state.json");
        let mut staging = tempfile::Builder::new()
            .prefix(".gc-state-")
            .tempfile_in(&self.home)
            .map_err(|e| Error::io("prepare GC state", &path, e))?;
        let bytes =
            serde_json::to_vec(state).map_err(|e| Error::caused_by("encode GC state", e))?;
        staging
            .write_all(&bytes)
            .and_then(|()| staging.as_file().sync_all())
            .map_err(|e| Error::io("persist GC state", &path, e))?;
        staging
            .persist(&path)
            .map_err(|e| Error::io("publish GC state", &path, e.error))?;
        Ok(())
    }
}

// Purpose: 같은 파일을 열었는지 확인하고 취소 가능한 공유·배타 잠금을 소유한다.
// Pattern: RAII Lock.
// Usage: 설치·프로젝트 등록·갱신·캐시 정리가 파일 수명에 맞는 잠금을 선택한다.
// Related: crates/kodstar-core/src/infrastructure/project/storage.rs, crates/kodstar-core/src/infrastructure/cache/removal.rs.

use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, Result};
use std::fs::{File, TryLockError};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

#[derive(Debug)]
pub(crate) struct FileLock {
    pub(crate) file: File,
    device: u64,
    inode: u64,
}

impl FileLock {
    fn open(path: &Path, create: bool) -> Result<Self> {
        let file = File::options()
            .read(true)
            .write(create)
            .create(create)
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(path)
            .map_err(|e| Error::io("open storage lock", path, e))?;
        let m = file
            .metadata()
            .map_err(|e| Error::io("inspect storage lock", path, e))?;
        if !m.is_file() || m.nlink() != 1 {
            return Err(Error::operation(format!(
                "expected a private regular lock file: {}",
                path.display()
            )));
        }
        Ok(Self {
            file,
            device: m.dev(),
            inode: m.ino(),
        })
    }

    // The open descriptor pins the original inode for the lease lifetime.
    pub(crate) fn verify(&self, path: &Path) -> Result<()> {
        let current = std::fs::symlink_metadata(path)
            .map_err(|e| Error::io("lock target changed; retry the command", path, e))?;
        if self.device != current.dev() || self.inode != current.ino() || current.nlink() != 1 {
            return Err(Error::operation(
                "lock target changed during acquisition; retry the command",
            ));
        }
        Ok(())
    }

    fn obtain(
        path: &Path,
        shared: bool,
        create: bool,
        cancel: Option<&Cancellation>,
    ) -> Result<Option<Self>> {
        if let Some(token) = cancel {
            token.check()?;
        }
        let lock = Self::open(path, create)?;
        loop {
            match if shared {
                lock.file.try_lock_shared()
            } else {
                lock.file.try_lock()
            } {
                Ok(()) => {
                    lock.verify(path)?;
                    return Ok(Some(lock));
                }
                Err(TryLockError::WouldBlock) => {
                    let Some(token) = cancel else { return Ok(None) };
                    let interval = match token.lock_wait_ms() {
                        0..=9 => 250,
                        10..=49 => 500,
                        50..=199 => 1000,
                        _ => 5000,
                    };
                    token.wait_for_lock(
                        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
                        interval,
                    )?;
                }
                Err(TryLockError::Error(e)) => return Err(Error::io("lock storage", path, e)),
            }
        }
    }

    pub(crate) fn try_acquire(path: &Path, shared: bool) -> Result<Option<Self>> {
        Self::obtain(path, shared, true, None)
    }

    pub(crate) fn acquire(path: &Path, shared: bool, cancel: &Cancellation) -> Result<Self> {
        Self::obtain(path, shared, true, Some(cancel))?
            .ok_or_else(|| Error::operation("lock unavailable"))
    }

    // Registration and cleanup must never create missing ownership records.
    pub(crate) fn existing(
        path: &Path,
        shared: bool,
        cancel: Option<&Cancellation>,
    ) -> Result<Option<Self>> {
        Self::obtain(path, shared, false, cancel)
    }
}

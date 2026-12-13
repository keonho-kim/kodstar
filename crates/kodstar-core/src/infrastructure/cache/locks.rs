// Purpose: 파일 잠금과 취소 가능한 획득 대기.
// Pattern: RAII Lock.
// Usage: cache의 registry·lease와 history의 저장소 잠금에 사용.
// Related: crates/kodstar-core/src/infrastructure/cache/mod.rs.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;

use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, Result};

#[derive(Debug)]
pub(crate) struct FileLock {
    _file: File,
}

impl FileLock {
    fn open(path: &Path) -> Result<File> {
        if std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            return Err(Error::operation(format!(
                "refusing symlink lock file: {}",
                path.display()
            )));
        }
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|error| Error::io("open cache lock", path, error))
    }

    fn lock(file: &File, path: &Path, shared: bool) -> Result<bool> {
        match if shared {
            file.try_lock_shared()
        } else {
            file.try_lock()
        } {
            Ok(()) => {
                // An uninstall may unlink the lock between open and acquisition.
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    let opened = file
                        .metadata()
                        .map_err(|e| Error::io("inspect acquired lock", path, e))?;
                    let current = std::fs::symlink_metadata(path).map_err(|e| {
                        Error::io("lock target changed; retry the command", path, e)
                    })?;
                    if opened.dev() != current.dev() || opened.ino() != current.ino() {
                        return Err(Error::operation(
                            "lock target changed during acquisition; retry the command",
                        ));
                    }
                }
                Ok(true)
            }
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(error)) => Err(Error::io("lock cache", path, error)),
        }
    }

    pub(crate) fn try_acquire(path: &Path, shared: bool) -> Result<Option<Self>> {
        let file = Self::open(path)?;
        Ok(Self::lock(&file, path, shared)?.then_some(Self { _file: file }))
    }

    pub(crate) fn acquire(path: &Path, shared: bool, cancel: &Cancellation) -> Result<Self> {
        cancel.check()?;
        let file = Self::open(path)?;
        while !Self::lock(&file, path, shared)? {
            // Short refreshes can complete within one millisecond. Back off
            // for long-running writers without reopening the path on each poll.
            let interval = match cancel.lock_wait_ms() {
                0..=9 => 250,
                10..=49 => 500,
                50..=199 => 1000,
                _ => 5000,
            };
            cancel.wait_for_lock(
                path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
                interval,
            )?;
        }
        Ok(Self { _file: file })
    }
}

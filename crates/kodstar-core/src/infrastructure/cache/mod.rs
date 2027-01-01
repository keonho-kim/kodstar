// Purpose: 공용 설치 홈과 프로젝트 내부 저장소의 위치 및 소유권 경계를 정의한다.
// Pattern: Resource Adapter.
// Usage: 프로젝트 선택과 캐시 정리가 같은 경로 규칙을 적용한다.
// Related: crates/kodstar-core/src/infrastructure/project/storage.rs, crates/kodstar-core/src/application/workspace/mod.rs.

pub(crate) mod catalog;
pub(crate) mod inspection;
pub(crate) mod legacy;
pub(crate) mod maintenance;
pub(crate) mod paths;
pub(crate) mod registry;
pub(crate) mod removal;

use crate::domain::diagnostics::{Error, Result};
use crate::infrastructure::project;
use std::fs::DirBuilder;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
pub(crate) struct CacheStore {
    pub home: PathBuf,
    pub bound: Option<std::sync::Arc<project::Binding>>,
}

pub(crate) fn now_seconds() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|error| Error::caused_by("system clock precedes Unix epoch", error))
}

impl CacheStore {
    /// Validate an existing installation without attempting a mkdir on each lookup.
    pub(crate) fn open_home(&self, create: bool) -> Result<bool> {
        let metadata = match self.home.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !create {
                    return Ok(false);
                }
                DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&self.home)
                    .map_err(|e| Error::io("create application home", &self.home, e))?;
                self.home
                    .symlink_metadata()
                    .map_err(|e| Error::io("inspect application home", &self.home, e))?
            }
            Err(e) => return Err(Error::io("inspect application home", &self.home, e)),
        };
        if !metadata.is_dir() {
            return Err(Error::operation(
                "application home must be a real directory",
            ));
        }
        Ok(true)
    }

    // Callers supply canonical paths. In particular, initializing $HOME
    // must never turn the installation directory into a project cache.
    pub(crate) fn check_root(&self, root: &Path) -> Result<()> {
        if root.parent().is_none() {
            return Err(Error::argument(
                "refusing to initialize the filesystem root; choose a project directory",
            ));
        }
        if root.starts_with(&self.home)
            || root.iter().any(crate::domain::source::internal_name)
            || self.home == project::directory(root)
        {
            return Err(Error::argument(
                "project root overlaps internal storage; choose a project directory",
            ));
        }
        Ok(())
    }
}

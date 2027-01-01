// Purpose: 프로젝트별 배타 잠금과 소유권 재검증 후 재구축 가능한 DB 파일만 제거한다.
// Pattern: Filesystem Adapter.
// Usage: application cache 정책이 선택한 후보의 삭제를 요청.
// Related: crates/kodstar-core/src/infrastructure/cache/inspection.rs, crates/kodstar-core/src/infrastructure/project/storage.rs.

use super::{
    CacheStore,
    catalog::{Owner, Record},
    inspection, legacy,
};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use crate::infrastructure::project::{self, storage::ProjectCache};
use std::fs;
use std::path::Path;

pub(crate) enum Removal {
    Removed,
    Protected(&'static str),
}

pub(crate) fn remove(
    store: &CacheStore,
    record: &Record,
    expected_last_used: Option<u64>,
    cancel: &Cancellation,
) -> Result<Removal> {
    let root = &record.root;
    let Owner::Local(identity) = &record.owner else {
        return legacy::remove(store, root, expected_last_used, true, cancel);
    };
    if !project::matches_root(store, root, identity) || !project::present(root)? {
        return Ok(Removal::Protected("project_changed"));
    }
    let dir = project::directory(root);
    let Some(lease) = ProjectCache::try_lease(dir.clone(), identity, false)? else {
        return Ok(Removal::Protected("active"));
    };
    if expected_last_used.is_some_and(|stamp| stamp != lease.last_used) {
        return Ok(Removal::Protected("recently_used"));
    }
    let state = inspection::inspect(&dir, inspection::Layout::Project, cancel, None)?;
    if !state.safe {
        return Ok(Removal::Protected("unknown_data"));
    }
    if !state.populated {
        return Ok(Removal::Protected("already_absent"));
    }
    let pinned = pin(&dir)?;
    lease.verify_directory(&pinned)?;
    cancel.check()?;
    unlink(&pinned, &dir, inspection::database_files())?;
    Ok(Removal::Removed)
}

// Both layouts delete only verified names relative to an open directory.
pub(super) fn pin(dir: &Path) -> Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::File::options()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
        .open(dir)
        .map_err(|e| Error::io("open cache for removal", dir, e))
}

pub(super) fn unlink(
    pinned: &fs::File,
    dir: &Path,
    names: impl Iterator<Item = &'static str>,
) -> Result<()> {
    for name in names {
        match nix::unistd::unlinkat(pinned, name, nix::unistd::UnlinkatFlags::NoRemoveDir) {
            Ok(()) | Err(nix::errno::Errno::ENOENT) => {}
            Err(e) => {
                return Err(Error::io(
                    "remove managed file; cleanup may be partial",
                    &dir.join(name),
                    e.into(),
                ));
            }
        }
    }
    Ok(())
}

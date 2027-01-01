// Purpose: 이전 홈 기반 분석 캐시의 소유권을 확인해 목록과 명시적 정리에만 제공한다.
// Pattern: Migration Adapter.
// Usage: 캐시 관리와 설치 제거에서만 이전 형식을 읽으며 프로젝트 조회에는 사용하지 않는다.
// Related: crates/kodstar-core/src/infrastructure/cache/catalog.rs, crates/kodstar-core/src/infrastructure/installation/removal.rs.

use super::{
    CacheStore,
    catalog::{Owner, Record},
    inspection,
    paths::{PLATFORM, cache_key, path_from_bytes},
    removal::{self, Removal},
};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use crate::infrastructure::filesystem::locks::FileLock;
use serde::Deserialize;
use std::{
    fs::{self, File},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectRecord {
    cache_key_version: u32,
    platform: String,
    #[serde(rename = "root")]
    _display: String,
    root_bytes: Vec<u8>,
    last_used: u64,
}

pub(crate) fn is_key(name: &str) -> bool {
    name.len() == 64
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn read_record(directory: &Path) -> Result<(PathBuf, u64)> {
    let path = directory.join("project.json");
    let file = File::options()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(&path)
        .map_err(|error| Error::io("open project registration", &path, error))?;
    let meta = file
        .metadata()
        .map_err(|e| Error::io("inspect legacy marker", &path, e))?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(Error::operation("unsafe legacy registration"));
    }
    let modified = meta
        .modified()
        .map_err(|error| Error::io("read cache usage time", &path, error))?;
    let mut bytes = Vec::new();
    file.take(65537)
        .read_to_end(&mut bytes)
        .map_err(|error| Error::io("read project registration", &path, error))?;
    if bytes.len() > 65536 {
        return Err(Error::operation("project registration exceeds 64 KiB"));
    }
    let mut record: ProjectRecord = serde_json::from_slice(&bytes).map_err(|error| {
        Error::private_input(
            crate::domain::diagnostics::ErrorKind::Operation,
            "invalid project registration (input excerpt omitted)",
            error,
        )
    })?;
    if record.cache_key_version != 1 || record.platform != PLATFORM {
        return Err(Error::operation(
            "unsupported cache key version or path platform; recreate the cache explicitly",
        ));
    }
    let root = path_from_bytes(&record.root_bytes)?;
    if !root.is_absolute()
        || directory.file_name().and_then(|name| name.to_str()) != Some(cache_key(&root).as_str())
    {
        return Err(Error::operation(
            "project registration has an invalid root fingerprint",
        ));
    }
    if let Ok(duration) = modified.duration_since(UNIX_EPOCH) {
        record.last_used = record.last_used.max(duration.as_secs());
    }
    Ok((root, record.last_used))
}

fn inspect(dir: PathBuf, cancel: &Cancellation) -> Result<Record> {
    let (root, last_used) = read_record(&dir)?;
    let mut state = inspection::inspect(&dir, inspection::Layout::Legacy, cancel, None)?;
    let lock = dir.join("lease.lock");
    let active = if state.safe && lock.is_file() {
        FileLock::existing(&lock, false, None)?.is_none()
    } else {
        state.safe = false;
        state.reason = Some("unknown_data");
        false
    };
    Ok(Record {
        root,
        directory: dir,
        owner: Owner::Legacy,
        state,
        last_used,
        active,
    })
}

/// A targeted cleanup can retire one previous installation's cache
/// without authorizing a scan of other projects.
pub(super) fn for_root(
    store: &CacheStore,
    root: &Path,
    cancel: &Cancellation,
) -> Result<Option<Record>> {
    let dir = store.home.join(cache_key(root));
    match dir.symlink_metadata() {
        Ok(m) if m.is_dir() => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io("inspect previous cache", &dir, e)),
        _ => return Err(Error::operation("unsafe previous cache directory")),
    }
    let record = inspect(dir, cancel)?;
    if record.root != root {
        return Err(Error::operation(
            "previous cache belongs to a different root",
        ));
    }
    Ok(Some(record))
}

pub(super) fn visit(
    store: &CacheStore,
    cancel: &Cancellation,
    mut add: impl FnMut(Result<Record>) -> Result<()>,
) -> Result<()> {
    let entries = match fs::read_dir(&store.home) {
        Ok(v) => v,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io("list legacy caches", &store.home, e)),
    };
    for item in entries {
        cancel.check()?;
        let item = item.map_err(|e| Error::io("read legacy cache", &store.home, e))?;
        if !item.file_name().to_str().is_some_and(is_key)
            || !item
                .file_type()
                .map_err(|e| Error::io("inspect legacy cache", &item.path(), e))?
                .is_dir()
        {
            continue;
        }
        add(inspect(item.path(), cancel))?;
    }
    Ok(())
}

pub(super) fn remove(
    store: &CacheStore,
    expected_root: &Path,
    expected_last_used: Option<u64>,
    wait: bool,
    cancel: &Cancellation,
) -> Result<Removal> {
    let registry = if wait {
        Some(FileLock::acquire(
            &store.home.join("registry.lock"),
            false,
            cancel,
        )?)
    } else {
        FileLock::try_acquire(&store.home.join("registry.lock"), false)?
    };
    let Some(_registry) = registry else {
        return Ok(Removal::Protected("registry_busy"));
    };
    let directory = store.home.join(cache_key(expected_root));
    let metadata = match fs::symlink_metadata(&directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Removal::Protected("already_absent"));
        }
        Err(error) => return Err(Error::io("inspect removal target", &directory, error)),
    };
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Ok(Removal::Protected("unknown_data"));
    }
    let pinned = removal::pin(&directory)?;
    let Some(lease) = FileLock::existing(&directory.join("lease.lock"), false, None)? else {
        return Ok(Removal::Protected("active"));
    };
    let inspection = inspection::inspect(&directory, inspection::Layout::Legacy, cancel, None)?;
    if !inspection.safe {
        return Ok(Removal::Protected("unknown_data"));
    }
    let (root, last_used) = read_record(&directory)?;
    if expected_last_used.is_some_and(|expected| last_used != expected) {
        return Ok(Removal::Protected("recently_used"));
    }
    if root != expected_root {
        return Err(Error::operation("cache root changed before removal"));
    }
    lease.verify(&directory.join("lease.lock"))?;
    let opened = pinned
        .metadata()
        .map_err(|e| Error::io("inspect open cache", &directory, e))?;
    if (metadata.dev(), metadata.ino()) != (opened.dev(), opened.ino()) {
        return Ok(Removal::Protected("project_changed"));
    }
    cancel.check()?;
    removal::unlink(
        &pinned,
        &directory,
        inspection::database_files().chain(["writer.lock", "lease.lock", "project.json"]),
    )?;
    let current = directory
        .symlink_metadata()
        .map_err(|e| Error::io("check retired cache", &directory, e))?;
    if (current.dev(), current.ino()) != (opened.dev(), opened.ino()) {
        return Err(Error::operation("previous cache changed during removal"));
    }
    fs::remove_dir(&directory).map_err(|error| {
        Error::io(
            "finish cache removal; inspect remaining files before retrying",
            &directory,
            error,
        )
    })?;
    Ok(Removal::Removed)
}

/// Uninstall validates every entry first, then rechecks ownership under lock.
pub(crate) fn uninstall(
    store: &CacheStore,
    directory: &Path,
    remove_files: bool,
    cancel: &Cancellation,
) -> Result<()> {
    let metadata = directory
        .symlink_metadata()
        .map_err(|e| Error::io("inspect previous cache", directory, e))?;
    if !metadata.is_dir() {
        return Err(Error::operation("unsafe previous cache directory"));
    }
    let (root, _) = read_record(directory)?;
    if remove_files {
        if !matches!(remove(store, &root, None, false, cancel)?, Removal::Removed) {
            return Err(Error::operation(
                "cache changed or became active during uninstall; remaining data was preserved",
            ));
        }
    } else {
        let _lease = FileLock::existing(&directory.join("lease.lock"), false, None)?
            .ok_or_else(|| Error::operation("analysis cache is in use"))?;
        if !inspection::inspect(directory, inspection::Layout::Legacy, cancel, None)?.safe {
            return Err(Error::operation(format!(
                "unknown cache data was preserved: {}",
                directory.display()
            )));
        }
    }
    Ok(())
}

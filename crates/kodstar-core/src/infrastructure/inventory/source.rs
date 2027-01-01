// Purpose: 고정된 루트 디렉터리에서 심볼릭 링크를 따르지 않고 원본을 스트리밍 검증.
// Pattern: Filesystem Adapter.
// Usage: refresh가 해시를 계산하고 분석 worker가 읽은 바이트를 같은 기준으로 확인.
// Related: crates/kodstar-core/src/infrastructure/inventory/refresh.rs, crates/kodstar-core/src/infrastructure/inventory/inputs/entry.rs.

use crate::domain::source::validate_project_path;
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use nix::{
    fcntl::{OFlag, open, openat},
    sys::stat::Mode,
};
use std::{
    fs::{File, Metadata},
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Component, Path},
};

// Darwin can reject links in every component atomically. O_NOFOLLOW_ANY
// and O_NOFOLLOW together are invalid. Other targets walk one fd at a time.
#[cfg(target_os = "macos")]
const NO_LINKS: OFlag = OFlag::from_bits_retain(nix::libc::O_NOFOLLOW_ANY);
#[cfg(not(target_os = "macos"))]
const NO_LINKS: OFlag = OFlag::O_NOFOLLOW;
const FLAGS: OFlag = OFlag::O_RDONLY
    .union(OFlag::O_CLOEXEC)
    .union(NO_LINKS)
    .union(OFlag::O_NONBLOCK);
const DIR: OFlag = FLAGS.union(OFlag::O_DIRECTORY);

pub(super) fn root(path: &Path) -> Result<(File, [u8; 16])> {
    let fail = |e: nix::errno::Errno| Error::io("open project root", path, e.into());
    let mut parts = path.components();
    if parts.next() != Some(Component::RootDir) {
        return Err(Error::operation(
            "inventory requires a canonical project root",
        ));
    }
    if !parts
        .clone()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(Error::operation("invalid project root"));
    }
    #[cfg(target_os = "macos")]
    let directory = open(path, DIR, Mode::empty()).map_err(fail)?;
    #[cfg(not(target_os = "macos"))]
    let directory = {
        let mut directory = open("/", DIR, Mode::empty()).map_err(fail)?;
        for part in parts {
            directory = openat(&directory, part.as_os_str(), DIR, Mode::empty()).map_err(fail)?;
        }
        directory
    };
    let file = File::from(directory);
    let meta = file
        .metadata()
        .map_err(|e| Error::io("inspect project root", path, e))?;
    let mut identity = [0; 16];
    identity[..8].copy_from_slice(&meta.dev().to_le_bytes());
    identity[8..].copy_from_slice(&meta.ino().to_le_bytes());
    Ok((file, identity))
}

pub(super) fn stamp(meta: &Metadata) -> [u8; 56] {
    fields([
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.mtime() as u64,
        meta.mtime_nsec() as u64,
        meta.ctime() as u64,
        meta.ctime_nsec() as u64,
    ])
}

// Compare in the directory that was opened and identified by the caller.
// A lookup never follows the leaf symlink and never reads source bytes.
pub(super) fn unchanged(directory: &File, path: &Path, expected: &[u8]) -> bool {
    use nix::{
        fcntl::AtFlags,
        sys::stat::{SFlag, fstatat},
    };
    let Ok(m) = fstatat(directory, path, AtFlags::AT_SYMLINK_NOFOLLOW) else {
        return false;
    };
    let mode = SFlag::from_bits_truncate(m.st_mode);
    #[cfg(target_os = "macos")]
    let device = m.st_dev as u64;
    #[cfg(target_os = "linux")]
    let device = m.st_dev;
    mode & SFlag::S_IFMT == SFlag::S_IFREG
        && fields([
            device,
            m.st_ino,
            m.st_size as u64,
            m.st_mtime as u64,
            m.st_mtime_nsec as u64,
            m.st_ctime as u64,
            m.st_ctime_nsec as u64,
        ]) == expected
}
fn fields(values: [u64; 7]) -> [u8; 56] {
    let mut bytes = [0; 56];
    for (chunk, num) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(values) {
        chunk.copy_from_slice(&num.to_le_bytes());
    }
    bytes
}

#[cfg(target_os = "macos")]
fn open_file(root: &File, path: &Path) -> Result<File> {
    validate_project_path(path)?;
    openat(root, path, FLAGS, Mode::empty())
        .map(File::from)
        .map_err(|e| Error::io("open project input", path, e.into()))
}

#[cfg(not(target_os = "macos"))]
fn open_file(root: &File, path: &Path) -> Result<File> {
    validate_project_path(path)?;
    let mut parent = None;
    let mut parts = path.components().peekable();
    while let Some(part) = parts.next() {
        let flags = if parts.peek().is_some() { DIR } else { FLAGS };
        let fd = openat(
            parent.as_ref().unwrap_or(root),
            part.as_os_str(),
            flags,
            Mode::empty(),
        )
        .map_err(|e| Error::io("open project input", path, e.into()))?;
        parent = Some(File::from(fd));
    }
    parent.ok_or_else(|| Error::operation("missing source path"))
}

pub(super) fn changed(path: &Path) -> Error {
    Error::operation(format!(
        "source changed during analysis, refresh the project: {}",
        path.display()
    ))
}

/// Always hash the complete file. The caller may keep only a bounded prefix or no bytes.
pub(super) fn read(
    root: &File,
    path: &Path,
    size: u64,
    expected: Option<&[u8; 56]>,
    keep: usize,
    cancel: &Cancellation,
) -> Result<([u8; 32], Vec<u8>)> {
    cancel.check()?;
    let mut file = open_file(root, path)?;
    let inspect = |file: &File| {
        file.metadata()
            .map_err(|e| Error::io("inspect project input", path, e))
    };
    let meta = inspect(&file)?;
    let before = stamp(&meta);
    if !meta.is_file() || meta.len() != size || expected.is_some_and(|s| *s != before) {
        return Err(changed(path));
    }
    let capacity = keep.min(usize::try_from(size).unwrap_or(usize::MAX));
    let mut data = Vec::new();
    if capacity > 0 {
        data.try_reserve_exact(capacity)
            .map_err(|e| Error::caused_by("allocate source buffer", e))?;
    }
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0u8; 32768];
    let mut remaining = size;
    while remaining != 0 {
        cancel.check()?;
        let take = remaining.min(buffer.len() as u64) as usize;
        match file.read(&mut buffer[..take]) {
            Ok(0) => return Err(changed(path)),
            Ok(n) => {
                hasher.update(&buffer[..n]);
                data.extend_from_slice(&buffer[..n.min(capacity - data.len())]);
                remaining -= n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::io("read project input", path, e)),
        }
    }
    if before != stamp(&inspect(&file)?) {
        return Err(changed(path));
    }
    Ok((*hasher.finalize().as_bytes(), data))
}

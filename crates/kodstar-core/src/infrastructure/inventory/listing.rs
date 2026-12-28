// Purpose: 디렉터리 구성과 제외 규칙이 같을 때 파일 목록만 재사용하고 개별 파일을 재검사.
// Pattern: Incremental Scan.
// Usage: inventory::refresh가 동일 트랜잭션에서 검사하고 전체 순회가 성공하면 갱신.
// Related: crates/kodstar-core/src/infrastructure/inventory/refresh.rs, crates/kodstar-core/src/infrastructure/scan/mod.rs.

use super::{paths, source};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use crate::infrastructure::scan;
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    collections::HashSet,
    ffi::OsStr,
    fs,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_BYTES: usize = 128 * 1024;
const MAX_DIRS: usize = 2048;
const MAX_CHANGES: usize = 64;
const STAMP_BYTES: usize = 56;

fn field(digest: &mut blake3::Hasher, value: &[u8]) {
    digest.update(&(value.len() as u64).to_le_bytes());
    digest.update(value);
}

fn missing(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

// Ignore files may exclude themselves. Never infer their absence from the
// indexed files. Leave inherited rules to the full ignore walker.
fn policy(root: &Path, cache: &Path, exclude: &[String]) -> Option<blake3::Hasher> {
    let mut digest = blake3::Hasher::new();
    field(&mut digest, scan::policy::REVISION);
    if let Some(path) = ignore::gitignore::gitconfig_excludes_path()
        && !missing(&path)
    {
        let meta = fs::symlink_metadata(&path).ok()?;
        if !meta.is_file() {
            return None;
        }
        // WalkBuilder resolves global patterns relative to the process cwd.
        digest.update(&[1]);
        field(
            &mut digest,
            std::env::current_dir().ok()?.as_os_str().as_bytes(),
        );
        field(&mut digest, path.as_os_str().as_bytes());
        digest.update(&source::stamp(&meta));
    } else {
        digest.update(&[0]);
    }
    for dir in root.ancestors().skip(1) {
        if [".gitignore", ".ignore", ".git/info/exclude"]
            .iter()
            .any(|p| !missing(&dir.join(p)))
        {
            return None;
        }
    }
    for bytes in [root.as_os_str().as_bytes(), cache.as_os_str().as_bytes()]
        .into_iter()
        .chain(exclude.iter().map(|s| s.as_bytes()))
    {
        field(&mut digest, bytes);
    }
    // No rule sources under .git may be redirected outside the project.
    for name in [".git", ".git/info"] {
        match fs::symlink_metadata(root.join(name)) {
            Ok(m) if m.is_dir() => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            _ => return None,
        }
    }
    for name in [".gitignore", ".ignore", ".git/info/exclude"] {
        match fs::symlink_metadata(root.join(name)) {
            Ok(m) if m.is_file() => {
                digest.update(&[1]);
                digest.update(&source::stamp(&m));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                digest.update(&[0]);
            }
            _ => return None,
        }
    }
    Some(digest)
}

pub(super) struct Listing {
    policy: blake3::Hasher,
    directories: Vec<u8>,
    count: usize,
    started: u128,
}

impl Listing {
    pub(super) fn new(root: &Path, cache: &Path, excludes: &[String]) -> Option<Self> {
        Some(Self {
            started: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_nanos(),
            policy: policy(root, cache, excludes)?,
            directories: Vec::new(),
            count: 0,
        })
    }

    // A directory is recorded before its children, including empty directories.
    // Do not certify a directory modified while the walker was opening it.
    pub(super) fn record(&mut self, root: &Path, dir: &Path) -> bool {
        let Ok(relative) = dir.strip_prefix(root) else {
            return false;
        };
        let name = relative.as_os_str().as_bytes();
        if self.count == MAX_DIRS
            || self.directories.len() + name.len() + 1 + STAMP_BYTES > MAX_BYTES
        {
            return false;
        }
        let Ok(m) = fs::symlink_metadata(dir) else {
            return false;
        };
        // Linux directory times may be rounded to a scheduler tick. A new
        // entry in that same tick must force another walk before reuse.
        let age_guard = if cfg!(target_os = "linux") {
            1_000_000_000
        } else {
            0
        };
        if !m.is_dir()
            || m.ctime() < 0
            || m.ctime_nsec() <= 0
            || m.ctime() as u128 * 1_000_000_000 + m.ctime_nsec() as u128 + age_guard
                >= self.started
        {
            return false;
        }
        // A nested matcher could change without altering its directory stamp.
        if !name.is_empty()
            && [".git", ".gitignore", ".ignore"]
                .iter()
                .any(|f| !missing(&dir.join(f)))
        {
            return false;
        }
        self.directories.extend_from_slice(&source::stamp(&m));
        self.directories.extend_from_slice(name);
        self.directories.push(0);
        self.count += 1;
        true
    }

    pub(super) fn save(
        self,
        c: &Connection,
        root: &Path,
        cache: &Path,
        excludes: &[String],
        cancel: &Cancellation,
    ) -> Result<()> {
        if self.count == 0
            || policy(root, cache, excludes)
                .is_none_or(|end| end.finalize() != self.policy.finalize())
        {
            c.execute("DELETE FROM snapshot_walk", [])?;
            return Ok(());
        }
        let mut digest = self.policy.clone();
        field(&mut digest, &self.directories);
        let mut files = c.prepare("SELECT path FROM snapshot_files ORDER BY path")?;
        let mut rows = files.query([])?;
        while let Some(row) = rows.next()? {
            cancel.check()?;
            field(
                &mut digest,
                row.get_ref(0)?
                    .as_blob()
                    .map_err(|e| Error::caused_by("invalid inventory path", e))?,
            );
        }
        let digest = digest.finalize();
        c.execute(
            "INSERT INTO snapshot_walk(singleton,dirs,digest) VALUES(1,?1,?2)
             ON CONFLICT(singleton) DO UPDATE SET dirs=excluded.dirs,digest=excluded.digest
             WHERE dirs IS NOT excluded.dirs OR digest IS NOT excluded.digest",
            params![self.directories, digest.as_bytes()],
        )?;
        Ok(())
    }

    pub(super) fn edits(
        &self,
        c: &Connection,
        root: &Path,
        cancel: &Cancellation,
    ) -> Result<Option<Vec<scan::Entry>>> {
        let row = c
            .query_row(
                "SELECT dirs,digest FROM snapshot_walk JOIN manifest USING(singleton)
                 WHERE singleton=1 AND owner=token AND length(dirs)<=?1",
                [MAX_BYTES],
                |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, [u8; 32]>(1)?)),
            )
            .optional()?;
        let Some((data, digest)) = row else {
            return Ok(None);
        };
        let mut actual = self.policy.clone();
        field(&mut actual, &data);
        let mut known = HashSet::new();
        let mut remaining = data.as_slice();
        while !remaining.is_empty() {
            cancel.check()?;
            let Some((stamp, tail)) = remaining.split_at_checked(STAMP_BYTES) else {
                return Ok(None);
            };
            let Some(end) = tail.iter().position(|&v| v == 0) else {
                return Ok(None);
            };
            let dir = Path::new(OsStr::from_bytes(&tail[..end]));
            if !known.is_empty() {
                paths::relative(dir)?;
                if !dir.parent().is_some_and(|p| known.contains(p)) {
                    return Ok(None);
                }
            } else if !dir.as_os_str().is_empty() {
                return Ok(None);
            }
            if known.len() == MAX_DIRS || !known.insert(dir) {
                return Ok(None);
            }
            let Ok(meta) = fs::symlink_metadata(root.join(dir)) else {
                return Ok(None);
            };
            if !meta.is_dir() || source::stamp(&meta) != stamp {
                return Ok(None);
            }
            remaining = &tail[end + 1..];
        }
        if known.is_empty() {
            return Ok(None);
        }
        // Never update snapshot_files while iterating it. Larger edits use the
        // streaming walk, with the same size and change-during-read checks.
        let mut edits = Vec::new();
        let mut bytes = 0;
        let mut q = c.prepare("SELECT path,stamp FROM snapshot_files ORDER BY path")?;
        let mut rows = q.query([])?;
        while let Some(row) = rows.next()? {
            cancel.check()?;
            let raw = row
                .get_ref(0)?
                .as_blob()
                .map_err(|e| Error::caused_by("invalid inventory path", e))?;
            field(&mut actual, raw);
            let path = Path::new(OsStr::from_bytes(raw));
            paths::relative(path)?;
            if !path.parent().is_some_and(|p| known.contains(p)) {
                return Ok(None);
            }
            let Ok(metadata) = fs::symlink_metadata(root.join(path)) else {
                return Ok(None);
            };
            if !metadata.is_file() {
                return Ok(None);
            }
            if source::stamp(&metadata) != row.get::<_, [u8; 56]>(1)? {
                bytes += raw.len();
                if edits.len() == MAX_CHANGES || bytes > MAX_BYTES {
                    return Ok(None);
                }
                edits.push(scan::Entry {
                    relative: PathBuf::from(path),
                    metadata,
                });
            }
        }
        // Do not read any candidate file contents until every path is verified.
        Ok((*actual.finalize().as_bytes() == digest).then_some(edits))
    }
}

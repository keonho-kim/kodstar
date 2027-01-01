// Purpose: Discover the nearest project marker and validate cross-project locators.
// Pattern: Filesystem Adapter.
// Usage: Workspace selection, MCP binding and cache inspection.
// Related: crates/kodstar-core/src/infrastructure/project/registration.rs, crates/kodstar-core/src/application/workspace/mod.rs.

mod registration;
pub(crate) mod storage;
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use crate::infrastructure::{cache::CacheStore, filesystem};
use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

const MARKER: &str = "project.json";

/// A server binds one root and may reuse one validated local registration.
/// It never retains an open descriptor or a lease between requests.
#[derive(Debug)]
pub(crate) struct Binding {
    pub root: PathBuf,
    pub identity: String,
    verified: std::sync::OnceLock<registration::Verified>,
}

impl Binding {
    pub(crate) fn new(root: PathBuf, identity: String) -> Self {
        Self {
            root,
            identity,
            verified: std::sync::OnceLock::new(),
        }
    }
}

pub(crate) fn directory(root: &Path) -> PathBuf {
    root.join(crate::domain::source::PROJECT_STORAGE)
}

pub(crate) fn configuration(root: &Path) -> PathBuf {
    directory(root).join("config.toml")
}

pub(crate) fn present(root: &Path) -> Result<bool> {
    let dir = directory(root);
    match dir.symlink_metadata() {
        Ok(m) if m.is_dir() => {}
        Ok(_) => {
            return Err(Error::operation(format!(
                "project storage must be a real directory: {}",
                dir.display()
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(Error::io("inspect project storage", &dir, e)),
    }
    let marker = dir.join(MARKER);
    match marker.symlink_metadata() {
        Ok(m) if m.is_file() && m.nlink() == 1 => Ok(true),
        Ok(_) => Err(Error::operation(
            "project registration must be a private regular file",
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(Error::io("inspect project registration", &marker, e)),
    }
}

pub(crate) fn locate(cwd: &Path, cancel: &Cancellation) -> Result<Option<PathBuf>> {
    for root in cwd.ancestors() {
        cancel.check()?;
        if present(root)? {
            return Ok(Some(root.to_owned()));
        }
    }
    Ok(None)
}

// Catalog rows are only locators. Re-evaluate symlink ancestors and
// directory identity before entering a project from the global list.
pub(crate) fn matches_root(store: &CacheStore, root: &Path, identity: &str) -> bool {
    root.is_absolute()
        && store.check_root(root).is_ok()
        && root.canonicalize().is_ok_and(|path| path == root)
        && filesystem::project_identity(root).is_ok_and(|current| current == identity)
}

// Purpose: Resolve directories and verify filesystem identities at trust boundaries.
// Pattern: Filesystem Adapter.
// Usage: Project discovery, storage leases and inventory publication.
// Related: crates/kodstar-core/src/infrastructure/project/mod.rs, crates/kodstar-core/src/infrastructure/filesystem/locks.rs.

pub(crate) mod locks;

use crate::domain::diagnostics::{Error, Result};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(crate) fn canonical_directory(path: &Path) -> Result<PathBuf> {
    let root = fs::canonicalize(path)
        .map_err(|error| Error::io("resolve project directory", path, error))?;
    if !root.is_dir() {
        return Err(Error::argument(format!(
            "project root is not a directory: {}",
            path.display()
        )));
    }
    Ok(root)
}

pub(crate) fn project_identity(root: &Path) -> Result<String> {
    let metadata =
        fs::symlink_metadata(root).map_err(|error| Error::io("inspect project", root, error))?;
    directory_identity(&metadata)
}

pub(crate) fn directory_identity(metadata: &fs::Metadata) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    if !metadata.is_dir() {
        return Err(Error::operation("project is no longer a directory"));
    }
    Ok(format!("{}:{}", metadata.dev(), metadata.ino()))
}

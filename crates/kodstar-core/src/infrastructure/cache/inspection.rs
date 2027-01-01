// Purpose: Managed cache directory safety, byte inspection and scan budget.
// Pattern: Filesystem Adapter.
// Usage: Cache catalog and removal inspect entries under their existing leases.
// Related: crates/kodstar-core/src/infrastructure/cache/catalog.rs, crates/kodstar-core/src/infrastructure/cache/removal.rs.

use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, Result};
use std::{fs, os::unix::fs::MetadataExt, path::Path};

// Only rebuildable SQLite families may be deleted. Never infer ownership
// of backups, configuration or arbitrary files from the directory name.
pub(crate) const INDEX_FILES: &[&str] = &[
    "index.sqlite",
    "index.sqlite-wal",
    "index.sqlite-shm",
    "index.sqlite-journal",
];
pub(crate) const INVENTORY_FILES: &[&str] = &[
    "inventory.sqlite",
    "inventory.sqlite-wal",
    "inventory.sqlite-shm",
    "inventory.sqlite-journal",
];

pub(crate) fn database_files() -> impl Iterator<Item = &'static str> {
    INDEX_FILES.iter().chain(INVENTORY_FILES).copied()
}

/// Validate the database and its sidecars in one pass. The first entry
/// is the database whose identity keys the idle connection.
pub(crate) fn verify_files(directory: &Path, names: &[&str]) -> Result<Option<fs::Metadata>> {
    let mut database = None;
    for (index, name) in names.iter().enumerate() {
        let path = directory.join(name);
        let mut metadata = path.symlink_metadata();
        // SQLite may unlink the WAL, SHM or journal when its last reader
        // closes. A racing lstat can return the old regular file with no
        // links. Validate the current directory entry again, without ever
        // following a replacement symlink or accepting a hard link.
        if index != 0
            && metadata
                .as_ref()
                .is_ok_and(|m| m.is_file() && m.nlink() == 0)
        {
            metadata = path.symlink_metadata();
        }
        match metadata {
            Ok(m) if m.is_file() && m.nlink() == 1 => {
                if index == 0 {
                    database = Some(m);
                }
            }
            Ok(_) => {
                return Err(Error::operation(format!(
                    "unsafe database or sidecar: {}",
                    path.display()
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io("inspect database file", &path, e)),
        }
    }
    Ok(database)
}

pub(crate) struct ScanBudget {
    pub resume_after: Option<i64>,
    remaining: usize,
    deadline: std::time::Instant,
}
impl ScanBudget {
    pub(crate) fn new(resume_after: Option<i64>) -> Self {
        Self {
            resume_after,
            remaining: 512,
            deadline: std::time::Instant::now() + std::time::Duration::from_millis(50),
        }
    }
    pub(crate) fn deadline(&self) -> std::time::Instant {
        self.deadline
    }
    pub(super) fn advance(&mut self) -> bool {
        if self.remaining == 0 || std::time::Instant::now() >= self.deadline {
            return false;
        }
        self.remaining -= 1;
        true
    }
}

pub(crate) struct Inspection {
    pub bytes: u64,
    pub populated: bool,
    pub safe: bool,
    pub bytes_complete: bool,
    pub reason: Option<&'static str>,
}

#[derive(PartialEq)]
pub(super) enum Layout {
    Project,
    Legacy,
}

pub(super) fn inspect(
    directory: &Path,
    layout: Layout,
    cancel: &Cancellation,
    mut budget: Option<&mut ScanBudget>,
) -> Result<Inspection> {
    let mut result = Inspection {
        bytes: 0,
        populated: false,
        safe: true,
        bytes_complete: true,
        reason: None,
    };
    for entry in fs::read_dir(directory)
        .map_err(|error| Error::io("inspect cache directory", directory, error))?
    {
        cancel.check()?;
        if budget
            .as_deref_mut()
            .is_some_and(|budget| !budget.advance())
        {
            result.safe = false;
            result.bytes_complete = false;
            result.reason = Some("scan_limit");
            break;
        }

        let entry = entry.map_err(|error| Error::io("read cache entry", directory, error))?;
        let metadata = match fs::symlink_metadata(entry.path()) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                result.bytes_complete = false;
                continue;
            }
            Err(error) => return Err(Error::io("inspect cache entry", &entry.path(), error)),
        };
        let name = entry.file_name();
        let name = name.to_str().unwrap_or_default();
        let database = INDEX_FILES.contains(&name) || INVENTORY_FILES.contains(&name);
        let persistent = matches!(name, "project.json" | "writer.lock")
            || if layout == Layout::Project {
                matches!(name, ".gitignore" | "config.toml")
            } else {
                name == "lease.lock"
            };
        if (!database && !persistent) || !metadata.is_file() || metadata.nlink() != 1 {
            result.safe = false;
            result.reason = Some("unknown_data");
            result.bytes_complete = false;
            break;
        }
        if layout == Layout::Project && persistent {
            continue;
        }
        result.populated = true;
        result.bytes = result
            .bytes
            .checked_add(metadata.len())
            .ok_or_else(|| Error::operation("cache byte count overflow"))?;
    }
    Ok(result)
}

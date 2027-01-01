// Purpose: Publish and decode the versioned local registration without overwriting user data.
// Pattern: Atomic File Publication.
// Usage: Project storage creates a marker only on initialization and validates it under a lease.
// Related: crates/kodstar-core/src/infrastructure/project/storage.rs, crates/kodstar-core/src/infrastructure/cache/inspection.rs.

use super::{MARKER, directory, present};
use crate::domain::diagnostics::{Error, Result};
use crate::infrastructure::{cache::inspection, filesystem};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::DirBuilderExt,
    path::Path,
};

const VERSION: u32 = 1;

// No absolute source paths are needed in the marker. A checkout or copy
// cannot inherit the right to open or clean another directory's databases.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registration<'a> {
    kodstar_project: u32,
    root_identity: &'a str,
    storage_identity: &'a str,
}

#[derive(Debug)]
pub(super) struct Verified {
    bytes: Box<[u8]>,
    storage_identity: String,
}

fn publish(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| Error::operation("missing project storage directory"))?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".registration-")
        .tempfile_in(dir)
        .map_err(|e| Error::io("prepare project registration", path, e))?;
    tmp.write_all(bytes)
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|e| Error::io("write project registration", path, e))?;
    match tmp.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(Error::io("publish project registration", path, e.error)),
    }
}

pub(super) fn initialize(root: &Path, identity: &str) -> Result<()> {
    if filesystem::project_identity(root)? != identity {
        return Err(Error::operation("project changed before initialization"));
    }
    let dir = directory(root);
    match fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(Error::io("create project storage", &dir, e)),
    }
    let storage_identity = filesystem::project_identity(&dir)?;
    let marker = dir.join(MARKER);
    // A concurrent initializer publishes the marker before creating any
    // database. Never adopt an existing SQLite file on the basis of its name.
    for name in inspection::database_files().chain(["writer.lock", "lease.lock"]) {
        let path = dir.join(name);
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io("inspect unregistered project storage", &path, e)),
            Ok(_) if present(root)? => return Ok(()),
            Ok(_) => {
                return Err(Error::operation(format!(
                    "unregistered storage at {} was preserved; move it aside before initializing",
                    path.display()
                )));
            }
        }
    }
    let record = Registration {
        kodstar_project: VERSION,
        root_identity: identity,
        storage_identity: &storage_identity,
    };
    let data = serde_json::to_vec(&record)
        .map_err(|e| Error::caused_by("encode project registration", e))?;
    let mut ignore =
        String::from("/.gitignore\n/.registration-*\n/project.json\n/writer.lock\n/config.toml\n");
    for name in inspection::database_files() {
        ignore.push('/');
        ignore.push_str(name);
        ignore.push('\n');
    }
    publish(&dir.join(".gitignore"), ignore.as_bytes())?;
    publish(&marker, &data)?;
    File::open(&dir)
        .and_then(|f| f.sync_all())
        .map_err(|e| Error::io("persist project storage", &dir, e))
}

pub(super) fn validate(
    file: &File,
    marker: &Path,
    directory: &Path,
    identity: &str,
    metadata: &std::fs::Metadata,
    binding: Option<&super::Binding>,
) -> Result<String> {
    let mut bytes = Vec::with_capacity(metadata.len().min(4096) as usize + 1);
    file.take(4097)
        .read_to_end(&mut bytes)
        .map_err(|e| Error::io("read project registration", marker, e))?;
    let current = filesystem::project_identity(directory)?;
    // Mtime doubles as last-use time and is not a validity token. A hit
    // requires the exact bytes and both fresh directory identities.
    let pinned = binding.filter(|b| b.identity == identity);
    if let Some(cached) = pinned.and_then(|b| b.verified.get())
        && cached.bytes.as_ref() == bytes
        && cached.storage_identity == current
    {
        return Ok(current);
    }
    let record: Registration = serde_json::from_slice(&bytes).map_err(|_| {
        Error::operation("invalid project registration; move .kodstar aside before initializing")
    })?;
    if bytes.len() > 4096
        || record.kodstar_project != VERSION
        || record.root_identity != identity
        || current != record.storage_identity
    {
        return Err(Error::operation(
            "project storage belongs to another directory or version; move .kodstar aside and run kodstar init",
        ));
    }
    if let Some(bound) = pinned {
        bound.verified.get_or_init(|| Verified {
            bytes: bytes.into_boxed_slice(),
            storage_identity: current.clone(),
        });
    }
    Ok(current)
}

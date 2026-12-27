// Purpose: 분석 입력이 되는 정규 파일의 ignore 순회.
// Pattern: Filesystem Adapter.
// Usage: inventory가 파일별 callback으로 소비.
// Related: crates/kodstar-core/src/infrastructure/inventory/refresh.rs.

//! Streaming filesystem discovery. Missing scan regions are fatal rather than deletions.

use std::fs::{self, Metadata};
use std::path::Path;

pub(crate) mod policy;

use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, Result};

pub(crate) struct Entry {
    pub relative: std::path::PathBuf,
    pub metadata: Metadata,
}

pub(crate) fn walk(
    root: &Path,
    cache_home: &Path,
    excludes: &[String],
    cancel: &Cancellation,
    directory: &mut dyn FnMut(&Path),
    emit: &mut dyn FnMut(Entry) -> Result<()>,
) -> Result<()> {
    let policy = policy::Policy::new(root, cache_home, excludes)?;
    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .hidden(false)
        .follow_links(false)
        .require_git(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .filter_entry(move |entry| {
            policy.accepts_entry(
                entry.path(),
                entry.file_type().is_some_and(|kind| kind.is_dir()),
            )
        });

    for entry in builder.build() {
        cancel.check()?;
        let entry = entry.map_err(|error| {
            Error::caused_by(
                "project scan incomplete; previous generation preserved",
                error,
            )
        })?;
        if entry.file_type().is_some_and(|kind| kind.is_dir()) {
            directory(entry.path());
            continue;
        }
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let absolute = entry.path();
        let relative = absolute
            .strip_prefix(root)
            .map_err(|_| Error::operation("scanner escaped project root"))?
            .to_path_buf();
        let metadata = fs::symlink_metadata(absolute)
            .map_err(|error| Error::io("read file metadata", absolute, error))?;
        if !metadata.is_file() {
            return Err(Error::operation("source type changed during scan"));
        }
        emit(Entry { relative, metadata })?;
    }
    Ok(())
}

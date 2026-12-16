// Purpose: 추적 상태의 변경 판정과 체크포인트 공개 정책.
// Pattern: Use Case.
// Usage: 공통 동기화와 이력 명령이 저장소 잠금 아래 호출.
// Related: crates/kodstar-core/src/infrastructure/history/content/blobs.rs, crates/kodstar-core/src/infrastructure/scan/mod.rs.

use crate::application::workspace::settings::Settings;
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
    history::HistoryState,
};
use crate::infrastructure::history::{Repository, catalog as history, paths::file_mode};
use crate::infrastructure::{cache::paths::path_bytes, scan};
use rusqlite::params;
use std::fs::{self, File};
use std::path::Path;

mod catalog;
mod seen;

pub(crate) fn run(
    repository: &mut Repository,
    cache_home: &Path,
    settings: &Settings,
    verify: bool,
    cancel: &Cancellation,
) -> Result<(HistoryState, i64)> {
    let _span = tracing::info_span!("capture", verify).entered();
    let connection = &mut repository.connection;
    let transaction =
        connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    // A watch connection may still have an old TEMP table. Only consult it if
    // this scan has initialized its own set of observations.
    let mut updates = None;
    let mut catalog = catalog::Catalog::new(&transaction)?;
    let previous_count = history::tracked(&transaction)?;
    let mut seen = seen::Seen::new(settings.memory_budget / 64);
    let mut tracked = 0u64;
    let mut updated = 0u64;
    scan::walk(
        &repository.root,
        cache_home,
        &settings.exclude,
        cancel,
        &mut |entry| {
            cancel.check()?;
            let absolute = &entry.absolute;
            let metadata = &entry.metadata;
            let path = path_bytes(&entry.relative);
            let (modified, changed) = scan::metadata_key(metadata)?;
            let kind = if metadata.file_type().is_symlink() {
                "symlink"
            } else {
                "file"
            };
            let mode = file_mode(metadata);
            let old = if previous_count == 0 {
                None
            } else {
                catalog.previous(&path)?
            };
            let matching_kind = old.as_ref().filter(|value| value.kind == kind);
            let previous = matching_kind.map(|value| value.blob);
            tracked += 1;
            let same_metadata = matching_kind.is_some_and(|value| {
                value.size == metadata.len()
                    && value.modified == modified
                    && value.changed == changed
                    && value.mode == mode
            });
            if !verify && same_metadata {
                return seen.push(&transaction, path, cancel);
            }
            let changes = match updates.as_mut() {
                Some(changes) => changes,
                None => updates.insert(catalog::Updates::new(&transaction)?),
            };
            let blob = {
                crate::infrastructure::history::paths::destination(
                    &repository.root,
                    &entry.relative,
                )?;
                let before = fs::symlink_metadata(absolute)
                    .map_err(|e| Error::io("inspect history input", absolute, e))?;
                if before.file_type() != metadata.file_type()
                    || before.len() != metadata.len()
                    || scan::metadata_key(&before)? != scan::metadata_key(metadata)?
                    || file_mode(&before) != mode
                {
                    return Err(Error::operation(
                        "history input changed after discovery; checkpoint was not published",
                    ));
                }
                let blob = if kind == "symlink" {
                    let target = fs::read_link(absolute)
                        .map_err(|e| Error::io("read history symlink", absolute, e))?;
                    let target = path_bytes(&target);
                    let size = target.len() as u64;
                    changes
                        .contents
                        .put(std::io::Cursor::new(target), size, previous, cancel)?
                } else {
                    let file = File::open(absolute)
                        .map_err(|e| Error::io("open history input", absolute, e))?;
                    let opened = file
                        .metadata()
                        .map_err(|e| Error::io("inspect opened history input", absolute, e))?;
                    if !opened.is_file()
                        || scan::metadata_key(&opened)? != scan::metadata_key(&before)?
                    {
                        return Err(Error::operation("history input changed before capture"));
                    }
                    changes
                        .contents
                        .put(file, metadata.len(), previous, cancel)?
                };
                let after = fs::symlink_metadata(absolute)
                    .map_err(|e| Error::io("recheck history input", absolute, e))?;
                if before.file_type() != after.file_type()
                    || before.len() != after.len()
                    || scan::metadata_key(&before)? != scan::metadata_key(&after)?
                    || file_mode(&before) != file_mode(&after)
                {
                    return Err(Error::operation(
                        "history input changed during capture; checkpoint was not published",
                    ));
                }
                blob
            };
            // A verified file may have new bytes despite matching timestamps.
            // Metadata-only edits refresh working without creating history entries.
            let content_changed =
                !matching_kind.is_some_and(|value| value.blob == blob && value.mode == mode);
            if !content_changed && same_metadata {
                return seen.push(&transaction, path, cancel);
            }
            updated += u64::from(content_changed);
            changes.observe(params![
                &path,
                blob,
                mode,
                kind,
                metadata.len(),
                modified,
                changed,
                content_changed
            ])?;
            if old.is_some() {
                seen.push(&transaction, path, cancel)?;
            }
            Ok(())
        },
    )?;
    let observed = updates.is_some();
    drop(updates);
    drop(catalog);
    let mut head = history::head(&transaction)?;
    let deleted = seen.deleted(&transaction, previous_count, cancel)?;
    let count = updated + deleted;
    let (id, created) = if let Some(parent) = head.checkpoint
        && count == 0
    {
        (parent, false)
    } else {
        let id = history::save(&transaction, head.checkpoint, count, tracked)?;
        if updated > 0 {
            transaction.execute("INSERT INTO entries SELECT ?1,path,blob,mode,kind FROM observed WHERE content_changed", [id])?;
        }
        if deleted != 0 {
            transaction.execute("INSERT INTO entries SELECT ?1,w.path,NULL,w.mode,w.kind FROM deleted_paths d CROSS JOIN working w ON w.path=d.path", [id])?;
        }
        history::advance(&transaction, id)?;
        head.checkpoint = Some(id);
        (id, true)
    };
    if deleted != 0 {
        transaction.execute_batch(
            "DELETE FROM working WHERE path IN (SELECT path FROM deleted_paths);
                                   DROP TABLE deleted_paths;",
        )?;
    }
    if observed {
        transaction.execute_batch("INSERT INTO working SELECT path,blob,mode,kind,size,modified,changed FROM observed WHERE true
        ON CONFLICT(path) DO UPDATE SET blob=excluded.blob,mode=excluded.mode,kind=excluded.kind,size=excluded.size,modified=excluded.modified,changed=excluded.changed;")?;
    }
    cancel.check()?;
    transaction.commit()?;
    let mut state = head.into_state(tracked);
    state.created = created;
    state.changed_files = count;
    Ok((state, id))
}

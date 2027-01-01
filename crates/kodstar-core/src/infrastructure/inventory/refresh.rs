// Purpose: 메타데이터가 달라진 입력을 검증하고 마지막 한 단계의 변경 경로만 저장.
// Pattern: Incremental Scan.
// Usage: inventory의 쓰기 트랜잭션 안에서 전체 경로 탐색이 성공해야 공개된다.
// Related: crates/kodstar-core/src/infrastructure/inventory/mod.rs, crates/kodstar-core/src/infrastructure/scan/mod.rs.

use super::{listing::Listing, source};
use crate::application::workspace::settings::Settings;
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use crate::infrastructure::scan;
use rusqlite::{Connection, OptionalExtension, params};
use std::{fs::File, os::unix::ffi::OsStrExt, path::Path};

pub(super) fn scan(
    connection: &Connection,
    directory: &File,
    root: &Path,
    cache_home: &Path,
    settings: &Settings,
    verify: bool,
    cancel: &Cancellation,
) -> Result<bool> {
    let mut listing = Listing::new(root, cache_home, &settings.exclude);
    let edits = match &listing {
        Some(hint) if !verify => hint.edits(
            connection,
            root,
            directory,
            cancel,
            super::listing::Purpose::Collect,
        )?,
        _ => None,
    };
    // A validated listing already checked every file and directory. Avoid
    // counting rows and preparing mutation statements on an unchanged tree.
    if edits.as_ref().is_some_and(Vec::is_empty) {
        return Ok(false);
    }
    let incremental = edits.is_some();
    let old_count: u64 =
        connection.query_row("SELECT count(*) FROM snapshot_files", [], |r| r.get(0))?;
    let mut previous =
        connection.prepare("SELECT stamp, hash FROM snapshot_files WHERE path=?1")?;
    let mut save =
        connection.prepare("INSERT OR REPLACE INTO snapshot_files VALUES(?1,?2,?3,?4)")?;
    let mut delta = connection.prepare("INSERT INTO snapshot_changes VALUES(?1,?2)")?;
    let mut changed = false;
    let mut found = 0u64;
    let mut seen = Seen::default();
    let mut visit = |entry: scan::Entry| -> Result<()> {
        let path = entry.relative.as_os_str().as_bytes();
        let stamp = source::stamp(&entry.metadata);
        let prior = if old_count == 0 {
            None
        } else {
            if !incremental {
                seen.push(connection, path, cancel)?;
            }
            previous
                .query_row([path], |r| {
                    Ok((r.get::<_, [u8; 56]>(0)?, r.get::<_, [u8; 32]>(1)?))
                })
                .optional()?
        };
        if let Some((saved, _)) = prior {
            found += 1;
            if !verify && saved == stamp {
                return Ok(());
            }
        }
        let size = entry.metadata.len();
        let (hash, _) = source::read(directory, &entry.relative, size, Some(&stamp), 0, cancel)?;
        if prior != Some((stamp, hash)) {
            save.execute(params![path, stamp, size, hash])?;
        }
        if prior.is_none_or(|(_, before)| before != hash) {
            if !changed {
                connection.execute("DELETE FROM snapshot_changes", [])?;
                changed = true;
            }
            // An empty baseline always needs a full walk, so do not store every
            // initial file path twice.
            if old_count != 0 {
                delta.execute(params![path, i32::from(prior.is_none())])?;
            }
        }
        Ok(())
    };
    if let Some(edits) = edits {
        for entry in edits {
            visit(entry)?;
        }
        return Ok(changed);
    }
    scan::walk(
        root,
        cache_home,
        &settings.exclude,
        cancel,
        &mut |path| {
            if let Some(current) = &mut listing
                && !current.record(root, path)
            {
                listing = None;
            }
        },
        &mut visit,
    )?;
    if found != old_count {
        if !changed {
            connection.execute("DELETE FROM snapshot_changes", [])?;
        }
        seen.flush(connection, cancel)?;
        let deleted = connection.execute(
            "INSERT INTO snapshot_changes SELECT path,-1 FROM snapshot_files
             WHERE path NOT IN (SELECT path FROM seen_paths)",
            [],
        )?;
        if found + deleted as u64 != old_count {
            return Err(Error::operation(
                "inventory scan and deletion counts differ",
            ));
        }
        connection.execute(
            "DELETE FROM snapshot_files WHERE path IN
             (SELECT path FROM snapshot_changes WHERE kind=-1)",
            [],
        )?;
        changed = true;
    }
    if let Some(listing) = listing {
        listing.save(connection, root, cache_home, &settings.exclude, cancel)?;
    } else {
        connection.execute("DELETE FROM snapshot_walk", [])?;
    }
    Ok(changed)
}

// Keep ordinary scans free of per-file TEMP writes. A NUL cannot occur in a Unix path.
#[derive(Default)]
struct Seen {
    paths: Vec<u8>,
    spilled: bool,
}
impl Seen {
    fn push(&mut self, c: &Connection, path: &[u8], cancel: &Cancellation) -> Result<()> {
        if self.paths.len() + path.len() + 1 > 256 * 1024 {
            self.flush(c, cancel)?;
        }
        self.paths.extend_from_slice(path);
        self.paths.push(0);
        Ok(())
    }
    fn flush(&mut self, c: &Connection, cancel: &Cancellation) -> Result<()> {
        if !self.spilled {
            c.execute_batch("CREATE TEMP TABLE seen_paths(path BLOB PRIMARY KEY) WITHOUT ROWID;")?;
            self.spilled = true;
        }
        let mut insert = c.prepare_cached("INSERT INTO seen_paths VALUES(?1)")?;
        for path in self.paths.split(|&b| b == 0).filter(|p| !p.is_empty()) {
            cancel.check()?;
            insert.execute([path])?;
        }
        self.paths.clear();
        Ok(())
    }
}

// Purpose: 정상 분석 시점의 순변화와 package 경계로 입력 탐색 범위를 선택.
// Pattern: Incremental Planning.
// Usage: pipeline이 writer에서 입력 범위를 결정하고 고정된 인벤토리를 탐색에 전달.
// Related: crates/kodstar-core/src/application/analysis/discovery.rs, crates/kodstar-core/src/infrastructure/inventory/mod.rs.

use crate::application::workspace::SelectedProject;
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use crate::infrastructure::{cache::paths::path_from_bytes, inventory::View};
use rusqlite::Connection;

pub(in crate::application::analysis) struct Selection {
    pub connection: View,
    pub single: bool,
    pub partial: bool,
    pub previous_files: u64,
}

pub(in crate::application::analysis) fn prepare(
    selected: &SelectedProject,
    previous: &Connection,
    full: bool,
    cancel: &Cancellation,
) -> Result<Selection> {
    let snapshot = selected
        .snapshot
        .as_ref()
        .ok_or_else(|| Error::operation("analysis requires a source inventory"))?;
    let connection = snapshot.open(cancel)?;
    let mut selection = Selection {
        connection,
        single: false,
        partial: false,
        previous_files: 0,
    };
    if full {
        return Ok(selection);
    }
    let prior = crate::infrastructure::index::metadata::source_token(previous)?;
    let Some(prior) = prior else {
        return Ok(selection);
    };
    // A failed analysis can leave the inventory ahead of the published index.
    // Apply a delta only if its base exactly matches the index we are reusing.
    if !selection.connection.query_row(
        "SELECT prior IS ?1 FROM manifest WHERE singleton=1",
        [prior],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(selection);
    }
    let count: u64 =
        selection
            .connection
            .query_row("SELECT count(*) FROM snapshot_changes", [], |r| r.get(0))?;
    selection.previous_files =
        crate::infrastructure::index::statistics::read(previous)?.scanned_files;
    // A sequential inventory is cheaper when most existing paths changed.
    if count == 0 || count > selection.previous_files / 2 {
        return Ok(selection);
    }
    let mut q = selection
        .connection
        .prepare("SELECT path FROM snapshot_changes WHERE kind<>0")?;
    let mut rows = q.query([])?;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        let path = path_from_bytes(&row.get::<_, Vec<u8>>(0)?)?;
        if super::super::module_identity::package_boundary(&path) {
            drop(rows);
            drop(q);
            return Ok(selection);
        }
    }
    drop(rows);
    drop(q);
    selection.partial = true;
    // In the pinned inventory a changed path can yield at most one work item.
    // Keep deletions in the scanner so removal events never queue before workers.
    selection.single = count == 1
        && selection.connection.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM snapshot_changes WHERE kind=-1)",
            [],
            |r| r.get(0),
        )?;
    Ok(selection)
}

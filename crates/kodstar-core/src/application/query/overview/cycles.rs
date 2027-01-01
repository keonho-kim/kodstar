// Purpose: 제한된 파일 import 그래프에서 순환하는 파일 그룹 산출.
// Pattern: Graph Projection.
// Usage: overview가 확인된 파일과 관계의 임시 테이블을 전달.
// Related: crates/kodstar-core/src/application/query/overview.rs.

use crate::domain::graph::Graph;
use rusqlite::Connection;

use crate::domain::{
    cancellation::Cancellation,
    diagnostics::Result,
    results::{OverviewPath, OverviewRow},
};
use crate::infrastructure::cache::paths::{encoding, path_from_bytes};

pub(super) fn groups<'a>(
    connection: &'a Connection,
    cancel: &'a Cancellation,
) -> Result<impl Iterator<Item = Result<OverviewRow>> + 'a> {
    let mut arcs = Vec::new();
    let mut statement = connection.prepare(
        "SELECT DISTINCT source_file,target_file FROM overview_edges
         WHERE source_file<>target_file AND relation IN ('imports','reexports','includes')
         ORDER BY source_file,target_file",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        let source = row.get::<_, i64>(0)?;
        let target = row.get::<_, i64>(1)?;
        arcs.push((source, target));
    }
    let graph = Graph::new(arcs, cancel)?;
    let (component, count) = graph.components(cancel)?;
    let mut groups = vec![Vec::new(); count];
    for (id, part) in graph.ids.into_iter().zip(component) {
        groups[part as usize].push(id)
    }
    groups.retain(|g| g.len() > 1);
    groups.sort_unstable_by_key(|g| (std::cmp::Reverse(g.len()), g[0]));
    let mut lookup = connection.prepare("SELECT path FROM files_rows WHERE id=?1")?;
    Ok(groups.into_iter().map(move |group| {
        cancel.check()?;
        let mut paths = Vec::with_capacity(group.len().min(32));
        for node in group.iter().take(32) {
            let raw: Vec<u8> = lookup.query_row([node], |row| row.get(0))?;
            let path = path_from_bytes(&raw)?;
            paths.push(OverviewPath {
                path: path.to_string_lossy().into_owned(),
                path_encoding: encoding(&path),
            });
        }
        Ok(OverviewRow::ImportCycle {
            files: group.len(),
            sample: paths,
        })
    }))
}

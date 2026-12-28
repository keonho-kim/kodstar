// Purpose: 확정된 헤더 순환을 강결합 요소로 묶고 공유하는 도달 집합을 한 번씩 계산한다.
// Pattern: Condensation DAG.
// Usage: C/C++ 선언 병합에 앞서 쓰기 연결에서 실행하며 예산을 넘으면 SQL로 계산한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/schema.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/reach.rs.

use super::Connection;
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use petgraph::{
    algo::kosaraju_scc,
    graph::{DiGraph, NodeIndex},
};
use rusqlite::{limits::Limit, params};

pub(super) fn prepare(c: &Connection, cancel: &Cancellation) -> Result<()> {
    // A conditional include can start a search, never prove a transitive edge.
    let nodes = c.cached_execute(
        "INSERT INTO cxx_roots SELECT DISTINCT target,target
        FROM cxx_include_conditions WHERE target IS NOT NULL",
        [],
    )?;
    if nodes == 0 {
        return Ok(());
    }
    let edges: usize = c.cached_row("SELECT count(*) FROM cxx_includes", [], |r| r.get(0))?;
    let limit = (c.limit(Limit::SQLITE_LIMIT_LENGTH)? as usize / 8).min(4 << 20);
    // Allow for graph nodes, adjacency, SCC traversal scratch and the
    // worst-case bitmap (one component per header). No allocation on fallback.
    let words = nodes.div_ceil(64);
    let bytes = nodes
        .saturating_mul(320 + words.saturating_mul(8))
        .saturating_add(edges.saturating_mul(48));
    if bytes > limit {
        let mut read = c.cached_prepare(
            "SELECT DISTINCT target FROM cxx_include_conditions WHERE target IS NOT NULL",
        )?;
        let mut rows = read.query([])?;
        while let Some(r) = rows.next()? {
            cancel.check()?;
            super::reach(c, r.get(0)?)?;
        }
        return Ok(());
    }
    let mut graph = DiGraph::<(), ()>::with_capacity(nodes, edges);
    let mut files = Vec::with_capacity(nodes);
    let mut read = c.cached_prepare("SELECT file FROM cxx_roots ORDER BY file")?;
    for row in read.query_map([], |r| r.get::<_, i64>(0))? {
        cancel.check()?;
        files.push(row?);
        graph.add_node(());
    }
    let mut read = c.cached_prepare(
        "SELECT i.source,i.target FROM cxx_includes i JOIN cxx_roots r ON r.file=i.source",
    )?;
    let mut rows = read.query([])?;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        let node = |id: i64| {
            files
                .binary_search(&id)
                .map(NodeIndex::new)
                .map_err(|_| Error::operation("missing include vertex"))
        };
        graph.add_edge(node(row.get(0)?)?, node(row.get(1)?)?, ());
    }
    drop(rows);
    let groups = kosaraju_scc(&graph);
    let mut component = vec![0; nodes];
    for (i, group) in groups.iter().enumerate() {
        for v in group {
            component[v.index()] = i;
        }
    }
    // In reverse topological order every successor row is already complete.
    let mut matrix = vec![0u64; words * groups.len()];
    let mut update = c.cached_prepare("UPDATE cxx_roots SET root=?1 WHERE file=?2")?;
    let mut insert = c.cached_prepare("INSERT INTO cxx_paths VALUES(?1,?2)")?;
    for (i, group) in groups.iter().enumerate() {
        cancel.check()?;
        let root = files[group[0].index()];
        let (done, rest) = matrix.split_at_mut(i * words);
        let current = &mut rest[..words];
        for &v in group {
            let slot = v.index();
            current[slot / 64] |= 1 << (slot % 64);
            if files[slot] != root {
                update.execute(params![root, files[slot]])?;
            }
            for neighbor in graph.neighbors(v) {
                let child = component[neighbor.index()];
                if child == i {
                    continue;
                }
                for (a, b) in current.iter_mut().zip(&done[child * words..]) {
                    *a |= *b;
                }
            }
        }
        for (j, &word) in current.iter().enumerate() {
            if word == 0 {
                continue;
            }
            cancel.check()?;
            let mut bits = word;
            while bits != 0 {
                let at = j * 64 + bits.trailing_zeros() as usize;
                insert.execute(params![root, files[at]])?;
                bits &= bits - 1;
            }
        }
    }
    tracing::info!(headers = nodes, components = groups.len(), "header graph");
    Ok(())
}

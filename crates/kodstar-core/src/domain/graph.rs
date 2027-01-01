// Purpose: Immutable dense adjacency with iterative, sink-first SCC decomposition.
// Pattern: Compressed Sparse Row.
// Usage: Derived indexes, import cycles and dataflow share a bounded graph snapshot.
// Related: crates/kodstar-core/src/infrastructure/index/routes.rs, crates/kodstar-core/src/application/query/overview/cycles.rs.

use crate::{Cancellation, Result};

pub(crate) struct Graph {
    pub ids: Vec<i64>,
    arcs: petgraph::csr::Csr,
}

impl Graph {
    // IDs can be sparse after deletes. The size limit applies to the input
    // edge count, not the largest SQLite row id.
    pub fn new(mut pairs: Vec<(i64, i64)>, cancel: &Cancellation) -> Result<Self> {
        cancel.check()?;
        pairs.sort_unstable();
        pairs.dedup();
        let mut ids = Vec::with_capacity(pairs.len() * 2);
        for &(a, b) in &pairs {
            ids.extend([a, b]);
        }
        ids.sort_unstable();
        ids.dedup();
        if ids.len() >= u32::MAX as usize {
            return Err(crate::Error::operation(
                "graph exceeds 32-bit node capacity",
            ));
        }
        let mut indexed = Vec::with_capacity(pairs.len());
        let mut row = 0;
        for (i, (source, target)) in pairs.into_iter().enumerate() {
            if i.is_multiple_of(1024) {
                cancel.check()?;
            }
            while ids[row] != source {
                row += 1;
            }
            let col = ids
                .binary_search(&target)
                .map_err(|_| crate::Error::operation("missing endpoint"))?;
            indexed.push((row as u32, col as u32));
        }
        let arcs = petgraph::csr::Csr::from_sorted_edges(&indexed)
            .map_err(|_| crate::Error::operation("invalid adjacency order"))?;
        Ok(Self { ids, arcs })
    }

    pub fn neighbors(&self, i: usize) -> &[u32] {
        self.arcs.neighbors_slice(i as u32)
    }

    /// Tarjan's active stack and DFS frames are independent. Popped SCCs
    /// cannot lower a live node's lowlink, even on a cross edge.
    pub fn components(&self, cancel: &Cancellation) -> Result<(Vec<u32>, usize)> {
        let n = self.ids.len();
        let mut order = vec![u32::MAX; n];
        let mut low = vec![0; n];
        let mut component = vec![u32::MAX; n];
        let mut active = Vec::new();
        let mut frames = Vec::new();
        let mut tick = 0;
        let mut count = 0;
        for root in 0..n {
            if order[root] != u32::MAX {
                continue;
            }
            frames.push((root, 0usize));
            while let Some((v, next)) = frames.last_mut() {
                let v = *v;
                if *next == 0 {
                    cancel.check()?;
                    order[v] = tick;
                    low[v] = tick;
                    tick += 1;
                    active.push(v);
                }
                if let Some(&to) = self.neighbors(v).get(*next) {
                    *next += 1;
                    let to = to as usize;
                    if order[to] == u32::MAX {
                        frames.push((to, 0));
                    } else if component[to] == u32::MAX {
                        low[v] = low[v].min(order[to]);
                    }
                    continue;
                }
                frames.pop();
                if low[v] == order[v] {
                    while let Some(node) = active.pop() {
                        component[node] = count;
                        if node == v {
                            break;
                        }
                    }
                    count += 1;
                }
                if let Some(&(parent, _)) = frames.last() {
                    low[parent] = low[parent].min(low[v]);
                }
            }
        }
        Ok((component, count as usize))
    }
}

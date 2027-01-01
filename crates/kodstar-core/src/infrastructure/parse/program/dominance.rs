// Purpose: Compute control dependencies from forward and reverse immediate dominators.
// Pattern: Lengauer-Tarjan with path compression.
// Usage: Cfg::control analyzes a bounded function with synthetic exit.
// Related: crates/kodstar-core/src/infrastructure/parse/program.rs.

use super::{Cfg, NodeIndex, Op, Program};
use fixedbitset::FixedBitSet;
use petgraph::Direction::{Incoming, Outgoing};

fn evaluate(v: usize, parent: &mut [usize], best: &mut [usize], semi: &[usize]) -> usize {
    let up = parent[v];
    if up != 0 && parent[up] != 0 {
        evaluate(up, parent, best, semi);
        if semi[best[up]] < semi[best[v]] {
            best[v] = best[up];
        }
        parent[v] = parent[up];
    }
    best[v]
}

impl Cfg<'_> {
    fn dominators(&self, entry: NodeIndex, reverse: bool) -> Vec<Option<NodeIndex>> {
        let dir = if reverse { Incoming } else { Outgoing };
        let g = &self.nodes;
        let len = g.node_count() + 1;
        // Index zero is the sentinel for a vertex outside the DFS tree.
        let mut order = vec![0; len];
        let mut vertices = vec![entry];
        let mut tree = vec![0; len];
        let mut stack = vec![(entry, 0)];
        while let Some((node, p)) = stack.pop() {
            if order[node.index()] != 0 {
                continue;
            }
            let index = vertices.len();
            order[node.index()] = index;
            vertices.push(node);
            tree[index] = p;
            stack.extend(g.neighbors_directed(node, dir).map(|n| (n, index)));
        }
        let mut semi: Vec<_> = (0..len).collect();
        let mut best = semi.clone();
        let mut ancestor = vec![0; len];
        let mut buckets = vec![Vec::new(); len];
        let mut idom = vec![0; len];
        for v in (2..vertices.len()).rev() {
            for pred in g.neighbors_directed(vertices[v], dir.opposite()) {
                let p = order[pred.index()];
                if p != 0 {
                    let u = evaluate(p, &mut ancestor, &mut best, &semi);
                    semi[v] = semi[v].min(semi[u]);
                }
            }
            buckets[semi[v]].push(v);
            let p = tree[v];
            ancestor[v] = p;
            for w in buckets[p].drain(..) {
                let u = evaluate(w, &mut ancestor, &mut best, &semi);
                idom[w] = if semi[u] < semi[w] { u } else { p };
            }
        }
        let mut result = vec![None; len - 1];
        for v in 2..vertices.len() {
            if idom[v] != semi[v] {
                idom[v] = idom[idom[v]]
            }
            result[vertices[v].index()] = Some(vertices[idom[v]]);
        }
        result
    }

    pub(super) fn control(&self, entry: NodeIndex, ir: &mut Program) {
        let dom = self.dominators(entry, false);
        let post = self.dominators(self.exit, true);
        for p in self.nodes.node_indices() {
            if !matches!(self.nodes[p].1, Op::Branch(_)) || (p != entry && dom[p.index()].is_none())
            {
                continue;
            }
            let mut seen = FixedBitSet::with_capacity(self.nodes.node_count());
            for arm in self.nodes.neighbors(p) {
                let mut cursor = Some(arm);
                while cursor != post[p.index()] {
                    let Some(n) = cursor else { break };
                    if seen.put(n.index()) {
                        break;
                    }
                    if n != self.exit && n != p {
                        ir.controls.push(crate::domain::program::Control(
                            self.nodes[p].0,
                            self.nodes[n].0,
                        ));
                    }
                    cursor = post[n.index()];
                }
            }
        }
        ir.controls.sort_unstable();
        ir.controls.dedup();
    }
}

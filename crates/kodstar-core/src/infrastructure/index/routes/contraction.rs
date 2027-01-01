// Purpose: Build a sparse elimination order and customize two directed unit metrics.
// Pattern: Customizable contraction hierarchy.
// Usage: Each replaced graph region writes its higher neighbors alongside reachability labels.
// Related: crates/kodstar-core/src/infrastructure/index/routes.rs, crates/kodstar-core/src/application/query/traversal/shortcut.rs.

use crate::{Cancellation, Result, domain::graph::Graph};
use smallvec::SmallVec;

#[derive(Clone, Copy, Default)]
struct Cost {
    distance: u32,
    // Zero denotes a base edge, -1 denotes multiple equally short paths.
    via: i64,
}
impl Cost {
    fn relax(&mut self, first: Self, second: Self, middle: i64) {
        if first.distance == 0 || second.distance == 0 {
            return;
        }
        let Some(new) = first.distance.checked_add(second.distance) else {
            return;
        };
        if self.distance == new {
            self.via = -1;
        } else if self.distance == 0 || new < self.distance {
            self.distance = new;
            self.via = if first.via < 0 || second.via < 0 {
                -1
            } else {
                middle
            };
        }
    }
}
type Pair = [Cost; 2];
type Neighbors = SmallVec<[(usize, Pair); 1]>;

fn arc<'a>(row: &'a mut Neighbors, rank: usize, remaining: &mut usize) -> Option<&'a mut Pair> {
    let index = match row.binary_search_by_key(&rank, |e| e.0) {
        Ok(i) => i,
        Err(i) => {
            if row.len() >= 1024 || *remaining == 0 {
                return None;
            }
            *remaining -= 1;
            row.insert(i, (rank, Pair::default()));
            i
        }
    };
    Some(&mut row[index].1)
}

pub(super) fn build(
    g: &Graph,
    budget: usize,
    cancel: &Cancellation,
) -> Result<Option<Vec<Vec<u8>>>> {
    let n = g.ids.len();
    let mut remaining = budget.saturating_sub(n * 112) / 192;
    if remaining == 0 {
        return Ok(None);
    }
    let mut degree = vec![0usize; n];
    for v in 0..n {
        for &w in g.neighbors(v) {
            degree[v] += 1;
            degree[w as usize] += 1;
        }
    }
    let mut order: Vec<_> = (0..n).collect();
    order.sort_unstable_by_key(|&v| (degree[v], v));
    let mut rank = vec![0; n];
    for (i, &v) in order.iter().enumerate() {
        rank[v] = i
    }
    let mut up = vec![Neighbors::new(); n];
    for v in 0..n {
        for &w in g.neighbors(v) {
            let w = w as usize;
            if v == w {
                continue;
            }
            let (lo, hi, dir) = if rank[v] < rank[w] {
                (v, w, 0)
            } else {
                (w, v, 1)
            };
            let Some(edge) = arc(&mut up[lo], rank[hi], &mut remaining) else {
                return Ok(None);
            };
            edge[dir].distance = 1;
        }
    }
    // Customization only visits lower triangles. A high-fill region can
    // always use the original projection without materializing shortcuts.
    let mut work = budget / 4;
    let mut rows = vec![Vec::new(); n];
    for &v in &order {
        cancel.check()?;
        let neighbors = std::mem::take(&mut up[v]);
        let count = neighbors.len();
        let cost = count.saturating_mul(count);
        if cost > work || count > 1024 {
            return Ok(None);
        }
        work -= cost;
        let row = &mut rows[v];
        row.reserve_exact(count * 32);
        for (slot, &(i, to_i)) in neighbors.iter().enumerate() {
            row.extend(g.ids[order[i]].to_le_bytes());
            for cost in to_i {
                row.extend(cost.distance.to_le_bytes());
                row.extend(cost.via.to_le_bytes());
            }
            for &(j, to_j) in &neighbors[slot + 1..] {
                let Some(arc) = arc(&mut up[order[i]], j, &mut remaining) else {
                    return Ok(None);
                };
                arc[0].relax(to_i[1], to_j[0], g.ids[v]);
                arc[1].relax(to_j[1], to_i[0], g.ids[v]);
            }
        }
    }
    Ok(Some(rows))
}

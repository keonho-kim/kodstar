// Purpose: Maintain a directed reachability index from changes in graph support.
// Pattern: Incremental SCC condensation and bounded two-hop labels.
// Usage: The analysis writer publishes labels atomically. Trace reads the same generation.
// Related: crates/kodstar-core/src/domain/graph.rs, crates/kodstar-core/src/infrastructure/index/links.rs, crates/kodstar-core/src/application/query/graph.rs.

mod contraction;

use crate::{Cancellation, Direction, Result, domain::graph::Graph};
use petgraph::unionfind::UnionFind;
use rusqlite::{Connection, OptionalExtension, params};

pub(super) const SCHEMA: &str = "
CREATE TABLE graph_labels(
 id INTEGER PRIMARY KEY,region INTEGER NOT NULL,component INTEGER NOT NULL,
 forward INTEGER NOT NULL,backward INTEGER NOT NULL,complete INTEGER NOT NULL,higher BLOB);
CREATE INDEX graph_regions ON graph_labels(region,component);
";

/// Capture support before replacing a source. Parallel call sites with the
/// same endpoints contribute only one arc to reachability.
pub(super) fn capture(c: &Connection) -> Result<()> {
    c.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS prior_arcs(
        src INTEGER,dst INTEGER,PRIMARY KEY(src,dst)) WITHOUT ROWID;
        DELETE FROM prior_arcs;
        INSERT OR IGNORE INTO prior_arcs SELECT e.source_id,e.target_id FROM dirty_sources d
        CROSS JOIN graph_edges e ON e.source_id=d.id;",
    )?;
    Ok(())
}

pub(crate) fn refresh(
    c: &Connection,
    full: bool,
    bytes: usize,
    cancel: &Cancellation,
) -> Result<()> {
    cancel.check()?;
    let _span = tracing::info_span!("route_labels").entered();
    let query = if full {
        c.execute("DELETE FROM graph_labels", [])?;
        "SELECT source_id,target_id FROM graph_edges"
    } else {
        // Recompute just the union of old weak components touched by +/-
        // supports. A removed bridge may split one region into several.
        c.execute_batch("CREATE TEMP TABLE IF NOT EXISTS graph_changed(id INTEGER PRIMARY KEY);
            DELETE FROM graph_changed;
            WITH current(src,dst) AS MATERIALIZED (
                SELECT DISTINCT e.source_id,e.target_id FROM dirty_sources d CROSS JOIN graph_edges e ON e.source_id=d.id
            ), removed AS (SELECT * FROM prior_arcs EXCEPT SELECT * FROM current),
               added AS (SELECT * FROM current EXCEPT SELECT * FROM prior_arcs),
               delta AS (SELECT * FROM removed UNION ALL SELECT * FROM added)
            INSERT INTO graph_changed SELECT src FROM delta UNION SELECT dst FROM delta;
            DELETE FROM prior_arcs;")?;
        if !c.query_row("SELECT EXISTS(SELECT 1 FROM graph_changed)", [], |r| {
            r.get::<_, bool>(0)
        })? {
            return Ok(());
        }
        // Rebuild on the first non-empty generation after an empty graph.
        // Do not publish labels for a fragment of a previously oversized graph.
        if !c.query_row("SELECT EXISTS(SELECT 1 FROM graph_labels)", [], |r| {
            r.get::<_, bool>(0)
        })? {
            return refresh(c, true, bytes, cancel);
        }
        c.execute_batch(
            "INSERT OR IGNORE INTO graph_changed SELECT id FROM graph_labels WHERE region IN (
            SELECT l.region FROM graph_changed d CROSS JOIN graph_labels l ON l.id=d.id);
            DELETE FROM graph_labels WHERE id IN graph_changed;",
        )?;
        "SELECT e.source_id,e.target_id FROM graph_changed d CROSS JOIN graph_edges e ON e.source_id=d.id"
    };
    let max = (bytes / 256).min(2_000_000);
    let mut stmt = c.prepare(query)?;
    let mut rows = stmt.query([])?;
    let mut pairs = Vec::new();
    while let Some(r) = rows.next()? {
        if pairs.len() == max {
            c.execute("DELETE FROM graph_labels", [])?;
            return Ok(());
        }
        if pairs.len().is_multiple_of(4096) {
            cancel.check()?;
        }
        pairs.push((r.get(0)?, r.get(1)?));
    }
    if pairs.is_empty() {
        return Ok(());
    }
    let g = Graph::new(pairs, cancel)?;
    let (scc, count) = g.components(cancel)?;
    let mut union = UnionFind::new(count);
    let mut degrees = vec![0u32; count];
    let mut arcs = Vec::new();
    for (i, &a) in scc.iter().enumerate() {
        for &j in g.neighbors(i) {
            let b = scc[j as usize];
            if a != b {
                union.union(a, b);
                degrees[a as usize] += 1;
                degrees[b as usize] += 1;
                arcs.push((a, b));
            }
        }
    }
    arcs.sort_unstable();
    arcs.dedup();
    // Dense hub masks are local to one weak component. On small regions
    // they encode the whole closure, elsewhere absence only proves a miss
    // when a required subset or topological condition fails.
    let mut regions = vec![i64::MAX; count];
    for (i, &a) in scc.iter().enumerate() {
        let region = union.find_mut(a) as usize;
        regions[region] = regions[region].min(g.ids[i]);
    }
    let mut rank: Vec<_> = (0..count).collect();
    let region = |i: usize| union.find(i as u32);
    rank.sort_unstable_by_key(|&i| (region(i), std::cmp::Reverse(degrees[i]), i));
    let mut forward = vec![0u64; count];
    let mut exact = fixedbitset::FixedBitSet::with_capacity(count);
    for hubs in rank.chunk_by(|a, b| region(*a) == region(*b)) {
        for (slot, &id) in hubs.iter().take(64).enumerate() {
            forward[id] = 1u64 << slot;
            if hubs.len() <= 64 {
                exact.insert(id)
            }
        }
    }
    let mut backward = forward.clone();
    // Tarjan numbers every sink before all of its predecessors.
    for &(a, b) in &arcs {
        forward[a as usize] |= forward[b as usize];
    }
    for &(a, b) in arcs.iter().rev() {
        backward[b as usize] |= backward[a as usize];
    }
    drop(arcs);
    for hubs in rank.chunk_by(|a, b| region(*a) == region(*b)) {
        if hubs.len() > 64 {
            continue;
        }
        // Only the first hub on any connecting path is needed. Preserve
        // both unpruned closures until every label in this region is decided.
        let mut out = [0u64; 64];
        let mut incoming = [0u64; 64];
        for (i, &node) in hubs.iter().enumerate() {
            out[i] = forward[node];
            incoming[i] = backward[node];
        }
        for (i, &node) in hubs.iter().enumerate() {
            forward[node] = prune(out[i], &incoming);
            backward[node] = prune(incoming[i], &out);
        }
    }
    drop(rank);
    drop(degrees);
    let shortcuts = contraction::build(&g, bytes / 2, cancel)?;
    let mut put = c.prepare("INSERT INTO graph_labels VALUES(?,?,?,?,?,?,?)")?;
    for (i, &component) in scc.iter().enumerate() {
        if i.is_multiple_of(1024) {
            cancel.check()?;
        }
        let id = component as usize;
        put.execute(params![
            g.ids[i],
            regions[union.find(component) as usize],
            component,
            forward[id] as i64,
            backward[id] as i64,
            exact.contains(id),
            shortcuts.as_ref().map(|rows| rows[i].as_slice())
        ])?;
    }
    Ok(())
}

fn prune(mut bits: u64, reverse: &[u64; 64]) -> u64 {
    let mut keep = 0;
    while bits != 0 {
        let slot = bits.trailing_zeros() as usize;
        if keep & reverse[slot] == 0 {
            keep |= 1u64 << slot;
        }
        bits &= bits - 1;
    }
    keep
}

#[derive(Copy, Clone)]
struct Label {
    region: i64,
    component: i64,
    forward: i64,
    backward: i64,
    complete: bool,
}

impl Label {
    fn possible(self, to: Self) -> bool {
        if self.region != to.region || self.component < to.component {
            return false;
        }
        if self.complete && to.complete {
            return self.forward & to.backward != 0;
        }
        to.forward & !self.forward == 0 && self.backward & !to.backward == 0
    }
}

pub(crate) fn possible(
    c: &Connection,
    from: i64,
    to: i64,
    direction: Direction,
) -> Result<Option<Direction>> {
    let mut get = c.prepare_cached(
        "SELECT region,component,forward,backward,complete FROM graph_labels WHERE id=?1",
    )?;
    let mut read = |id| {
        get.query_row([id], |r| {
            Ok(Label {
                region: r.get(0)?,
                component: r.get(1)?,
                forward: r.get(2)?,
                backward: r.get(3)?,
                complete: r.get(4)?,
            })
        })
        .optional()
    };
    let (Some(a), Some(b)) = (read(from)?, read(to)?) else {
        return Ok(Some(direction));
    };
    if c.query_row("SELECT EXISTS(SELECT 1 FROM symbol_aliases)", [], |r| {
        r.get::<_, bool>(0)
    })? {
        return Ok(Some(direction));
    }
    let forward = a.possible(b);
    let backward = b.possible(a);
    Ok(match direction {
        Direction::Out => forward.then_some(direction),
        Direction::In => backward.then_some(direction),
        Direction::Undirected => (a.region == b.region).then_some(direction),
        Direction::Both => match (forward, backward) {
            (true, true) => Some(direction),
            (true, false) => Some(Direction::Out),
            (false, true) => Some(Direction::In),
            (false, false) => None,
        },
    })
}

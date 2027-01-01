// Purpose: Validate a unique shortest witness against the requested edge filter before use.
// Pattern: Bidirectional upward search and shortcut unpacking.
// Usage: Trace falls back to ordered traversal for ties, mixed directions and missing labels.
// Related: crates/kodstar-core/src/infrastructure/index/routes/contraction.rs, crates/kodstar-core/src/application/query/traversal.rs.

use crate::{Cancellation, Direction, Error, Result};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BinaryHeap},
};

#[derive(Clone, Copy, Default)]
struct Step {
    distance: u32,
    parent: i64,
    via: i64,
}
type Search = BTreeMap<i64, Step>;

struct Reader<'a> {
    stmt: rusqlite::Statement<'a>,
    remaining: usize,
    cancel: &'a Cancellation,
}

impl Reader<'_> {
    fn edges(&mut self, id: i64, reverse: bool) -> Result<Option<Vec<(i64, Step)>>> {
        self.cancel.check()?;
        let Some(bytes) = self
            .stmt
            .query_row([id], |r| r.get::<_, Option<Vec<u8>>>(0))
            .optional()?
            .flatten()
        else {
            return Ok(None);
        };
        if !bytes.len().is_multiple_of(32) {
            return Err(Error::operation("invalid shortcut length"));
        }
        let cost = bytes.len() / 32 + 1;
        if cost > self.remaining {
            return Ok(None);
        }
        self.remaining -= cost;
        let pos = if reverse { 20 } else { 8 };
        let mut next = Vec::with_capacity(cost);
        for b in bytes.as_chunks::<32>().0 {
            let distance =
                u32::from_le_bytes(b[pos..pos + 4].try_into().expect("four byte weight"));
            if distance > 0 {
                let higher = i64::from_le_bytes(b[..8].try_into().expect("eight byte node"));
                let via = i64::from_le_bytes(
                    b[pos + 4..pos + 12].try_into().expect("eight byte witness"),
                );
                next.push((
                    higher,
                    Step {
                        distance,
                        parent: id,
                        via,
                    },
                ));
            }
        }
        Ok(Some(next))
    }

    fn ascend(&mut self, start: i64, reverse: bool) -> Result<Option<Search>> {
        let mut dist = BTreeMap::from([(start, Step::default())]);
        let mut queue = BinaryHeap::from([Reverse((0, start))]);
        while let Some(Reverse((d, v))) = queue.pop() {
            if d != dist[&v].distance {
                continue;
            }
            let Some(edges) = self.edges(v, reverse)? else {
                return Ok(None);
            };
            for (w, mut step) in edges {
                let Some(cost) = d.checked_add(step.distance) else {
                    return Ok(None);
                };
                let old = dist.get(&w).map(|s| s.distance);
                if old.is_none_or(|x| cost < x) {
                    step.distance = cost;
                    if dist[&v].via < 0 {
                        step.via = -1
                    }
                    dist.insert(w, step);
                    queue.push(Reverse((cost, w)));
                } else if old == Some(cost)
                    && let Some(tied) = dist.get_mut(&w)
                {
                    tied.via = -1;
                }
            }
        }
        Ok(Some(dist))
    }

    fn path(&mut self, start: i64, end: i64) -> Result<Option<Vec<(i64, i64)>>> {
        let Some(left) = self.ascend(start, false)? else {
            return Ok(None);
        };
        let Some(right) = self.ascend(end, true)? else {
            return Ok(None);
        };
        let mut best = u32::MAX;
        let mut peak = None;
        for (&id, a) in &left {
            if let Some(b) = right.get(&id) {
                let distance = a.distance.saturating_add(b.distance);
                if distance < best {
                    best = distance;
                    peak = (a.via >= 0 && b.via >= 0).then_some(id);
                } else if distance == best {
                    peak = None;
                }
            }
        }
        let Some(mid) = peak else { return Ok(None) };
        if best as usize > self.remaining {
            return Ok(None);
        }
        let mut stack = Vec::new();
        let mut cur = mid;
        while cur != end {
            let step = right[&cur];
            stack.push((cur, step.parent, step.via));
            cur = step.parent;
        }
        stack.reverse();
        cur = mid;
        while cur != start {
            let step = left[&cur];
            stack.push((step.parent, cur, step.via));
            cur = step.parent;
        }
        let mut path = Vec::new();
        while let Some((a, b, z)) = stack.pop() {
            if z == 0 {
                path.push((a, b));
                continue;
            }
            if z < 0 {
                return Ok(None);
            }
            let Some(incoming) = self.edges(z, true)? else {
                return Ok(None);
            };
            let Some(outgoing) = self.edges(z, false)? else {
                return Ok(None);
            };
            let Some((_, one)) = incoming.iter().find(|(id, _)| *id == a) else {
                return Ok(None);
            };
            let Some((_, two)) = outgoing.iter().find(|(id, _)| *id == b) else {
                return Ok(None);
            };
            stack.push((z, b, two.via));
            stack.push((a, z, one.via));
        }
        Ok((path.len() == best as usize).then_some(path))
    }
}

pub(in crate::application::query) fn try_path(
    c: &Connection,
    start: i64,
    end: i64,
    mode: Direction,
    budget: usize,
    cancel: &Cancellation,
) -> Result<Option<usize>> {
    if !matches!(mode, Direction::Out | Direction::In)
        || c.query_row("SELECT EXISTS(SELECT 1 FROM symbol_aliases)", [], |r| {
            r.get::<_, bool>(0)
        })?
    {
        return Ok(None);
    }
    let mut reader = Reader {
        stmt: c.prepare("SELECT higher FROM graph_labels WHERE id=?1")?,
        remaining: budget / 128,
        cancel,
    };
    let (a, b, dir) = if mode == Direction::Out {
        (start, end, "out")
    } else {
        (end, start, "in")
    };
    let Some(mut path) = reader.path(a, b)? else {
        return Ok(None);
    };
    if mode == Direction::In {
        path.reverse();
    }
    let mut get=c.prepare("SELECT id FROM q_allowed WHERE source_id=?1 AND target_id=?2 ORDER BY relation,start_byte,id LIMIT 1")?;
    let mut edges = Vec::with_capacity(path.len());
    for (source, target) in path {
        let Some(id) = get
            .query_row([source, target], |r| r.get::<_, i64>(0))
            .optional()?
        else {
            return Ok(None);
        };
        edges.push(id);
    }
    let mut put = c.prepare("INSERT INTO q_edges VALUES(?,?,?)")?;
    for (i, id) in edges.iter().enumerate() {
        put.execute(params![id, dir, i + 1])?;
    }
    Ok(Some(edges.len() + 1))
}

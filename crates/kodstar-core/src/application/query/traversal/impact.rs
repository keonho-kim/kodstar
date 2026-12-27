// Purpose: 방문 순서가 결과를 바꾸지 않는 영향도 조회를 깊이별로 처리.
// Pattern: Bounded Breadth-First Search.
// Usage: 파일·심볼 impact가 같은 세대의 심볼 수와 출력 한도를 전달.
// Related: crates/kodstar-core/src/application/query/traversal.rs, crates/kodstar-core/src/application/query/relationships.rs.

use super::{Limits, canonical_seeds, traverse, visited::Visited};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
    relations::Direction,
    results::QuerySummary,
};
use crate::infrastructure::index::cached::Sql;
use rusqlite::{Connection, params};

pub(in crate::application::query) fn run(
    c: &Connection,
    depth: Option<usize>,
    limits: Limits,
    symbols: u64,
    output: Option<usize>,
    cancel: &Cancellation,
    summary: &mut QuerySummary,
) -> Result<()> {
    // Incoming edges always lead to internal sources. If a visit limit could
    // truncate this generation, the ordered traversal must select the prefix.
    let mut queue = Vec::<i64>::new();
    let capacity = limits.memory_bytes / 2 / size_of::<i64>();
    if symbols > capacity as u64
        || limits.maximum.is_some_and(|n| symbols > n as u64)
        || queue.try_reserve_exact(symbols as usize).is_err()
        || queue.capacity() > capacity
    {
        return traverse(c, Direction::In, depth, limits, cancel, summary, None);
    }
    canonical_seeds(c)?;
    let sql = Sql::new(c)?;
    let mut visited = Visited::new(&sql, limits.memory_bytes / 2, cancel);
    let mut add = |queue: &mut Vec<i64>, id| -> Result<()> {
        let before = summary.visited_count;
        visited.admit(Some(id), None, None, summary)?;
        if summary.visited_count != before {
            if queue.len() as u64 >= symbols {
                return Err(Error::operation("impact exceeds indexed symbol count"));
            }
            queue.push(id);
        }
        Ok(())
    };
    let mut seeds = c.prepare("SELECT id FROM q_seeds")?;
    for seed in seeds.query_map([], |r| r.get(0))? {
        add(&mut queue, seed?)?;
    }
    let initial = queue.len();
    let mut incoming = c.prepare("SELECT id,source_id FROM q_allowed WHERE target_id=?1")?;
    let mut save = c.prepare("INSERT INTO q_edges VALUES(?1,'in',?2)")?;
    let mut cursor = 0;
    let mut level = 0;
    while cursor < queue.len() && depth.is_none_or(|n| level < n) {
        let end = queue.len();
        level += 1;
        // Each new source guarantees a distinct output group. A group's
        // target is expanded once, so deeper edges cannot change its count.
        // Keep a complete extra group for truncation and still visit all nodes.
        let emit = output.is_none_or(|n| end - initial <= n);
        while cursor < end {
            cancel.check()?;
            let mut edges = incoming.query([queue[cursor]])?;
            cursor += 1;
            while let Some(row) = edges.next()? {
                add(&mut queue, row.get(1)?)?;
                if emit {
                    save.execute(params![row.get::<_, i64>(0)?, level])?;
                }
            }
        }
    }
    Ok(())
}

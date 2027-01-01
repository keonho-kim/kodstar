// Purpose: 최종 관계 블록에서 조회 그래프와 전체 관계 통계를 함께 집계한다.
// Pattern: Materialized Projection.
// Usage: analysis가 한 트랜잭션에서 추적·갱신하며 doctor가 압축 근거를 대조한다.
// Related: crates/kodstar-core/src/infrastructure/index/schema.rs, crates/kodstar-core/src/infrastructure/index/relations/decode.rs, crates/kodstar-core/src/infrastructure/index/statistics.rs.

use super::{packed::codec::invalid, relations::decode};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
    relations::Resolution,
};
use rusqlite::{Connection, limits::Limit};

#[derive(Clone, Copy)]
pub(crate) struct Counts {
    pub(super) resolved: i64,
    pub(super) unresolved: i64,
}

pub(super) const SCHEMA: &str = "
CREATE TABLE graph_edges(
    id INTEGER PRIMARY KEY, fact_id INTEGER NOT NULL,
    source_id INTEGER NOT NULL, target_id INTEGER NOT NULL, rule_id INTEGER NOT NULL,
    inferred INTEGER NOT NULL DEFAULT 0 CHECK(inferred IN (0,1))
);
CREATE INDEX graph_out ON graph_edges(source_id);
CREATE INDEX graph_in ON graph_edges(target_id);
";

pub(super) const VIEWS: &str = "
CREATE VIEW graph_links AS
    SELECT id,fact_id,source_id,target_id,NULL AS external_key,
           CASE inferred WHEN 1 THEN 'inferred' ELSE 'resolved' END AS resolution,
           (SELECT value FROM relation_texts WHERE id=rule_id) AS rule
    FROM graph_edges;
CREATE VIEW resolved_links AS
    SELECT id,fact_id,source_id,target_id,NULL AS external_key,'resolved' AS resolution,
           (SELECT value FROM relation_texts WHERE id=rule_id) AS rule
    FROM graph_edges WHERE inferred=0;";

pub(crate) fn begin(c: &Connection) -> Result<()> {
    // A cascade may remove the last block for a source. Capture OLD as well
    // as NEW so a deleted declaration never leaves a dangling reverse edge.
    c.execute_batch(
        "
        CREATE TEMP TABLE IF NOT EXISTS dirty_sources(id INTEGER PRIMARY KEY);
        DELETE FROM dirty_sources;
        CREATE TEMP TRIGGER IF NOT EXISTS graph_insert AFTER INSERT ON main.relation_blocks BEGIN
            INSERT INTO dirty_sources VALUES(NEW.source_id) ON CONFLICT DO NOTHING;
        END;
        CREATE TEMP TRIGGER IF NOT EXISTS graph_update AFTER UPDATE ON main.relation_blocks BEGIN
            INSERT INTO dirty_sources VALUES(OLD.source_id),(NEW.source_id) ON CONFLICT DO NOTHING;
        END;
        CREATE TEMP TRIGGER IF NOT EXISTS graph_delete AFTER DELETE ON main.relation_blocks BEGIN
            INSERT INTO dirty_sources VALUES(OLD.source_id) ON CONFLICT DO NOTHING;
        END;
    ",
    )?;
    Ok(())
}

/// A full projection can also provide final coverage. A sparse fact ID space
/// falls back to SQLite's disk-backed DISTINCT count in statistics::refresh.
pub(crate) fn publish(c: &Connection, full: bool, cancel: &Cancellation) -> Result<Option<Counts>> {
    cancel.check()?;
    if !full {
        super::routes::capture(c)?;
        c.execute_batch(
            "DELETE FROM graph_edges WHERE source_id IN dirty_sources;
            INSERT INTO graph_edges SELECT r.id,r.fact_id,r.source_id,r.target_id,r.rule_id,r.resolution='inferred'
            FROM dirty_sources d CROSS JOIN relationship_rows r ON r.source_id=d.id
            WHERE r.resolution IN ('resolved','inferred') AND r.target_id IS NOT NULL;",
        )?;
        return Ok(None);
    }
    c.execute_batch("DELETE FROM graph_edges")?;
    if let Some(mut missing) = fact_bitmap(c)? {
        let totals = project(c, &mut missing, cancel)?;
        return Ok(Some(totals));
    }
    c.execute_batch(
        "INSERT INTO graph_edges SELECT id,fact_id,source_id,target_id,rule_id,resolution='inferred'
        FROM relationship_rows WHERE resolution IN ('resolved','inferred') AND target_id IS NOT NULL;",
    )?;
    Ok(None)
}

fn fact_bitmap(c: &Connection) -> Result<Option<Vec<u64>>> {
    // Budget at most 1/512 of the request (1 MiB cap) including batch scratch.
    let bytes = (c.limit(Limit::SQLITE_LIMIT_LENGTH)? as usize / 64).min(1 << 20);
    let capacity = bytes.saturating_sub(64 * 1024) / size_of::<u64>();
    let last: u64 = c.query_row("SELECT coalesce(max(id),0) FROM facts_rows", [], |r| {
        r.get(0)
    })?;
    let words = last / 64 + 1;
    let mut seen = Vec::new();
    if words > capacity as u64
        || seen.try_reserve_exact(words as usize).is_err()
        || seen.capacity() > capacity
    {
        return Ok(None);
    }
    seen.resize(words as usize, 0);
    Ok(Some(seen))
}

fn project(c: &Connection, missing: &mut [u64], cancel: &Cancellation) -> Result<Counts> {
    const BATCH: usize = 32;
    let values = ["(?,?,?,?,?,?)"; BATCH].join(",");
    let mut insert = c.prepare(&format!("INSERT INTO graph_edges VALUES {values}"))?;
    let mut edges = [[0i64; 6]; BATCH];
    let mut pending = 0;
    let mut totals = Counts {
        resolved: 0,
        unresolved: 0,
    };
    let mut select = c.prepare("SELECT source_id,count,payload FROM relation_blocks")?;
    let mut blocks = select.query([])?;
    while let Some(row) = blocks.next()? {
        cancel.check()?;
        let payload = row.get_ref(2)?.as_blob().map_err(rusqlite::Error::from)?;
        decode::visit(c, payload, row.get(1)?, row.get(0)?, |item| {
            // Do not copy external names. Resolved external edges count in
            // coverage, but only internal edges belong in the graph.
            let edge = item.into_owned(0);
            match edge.state {
                Resolution::Resolved | Resolution::Inferred => {
                    totals.resolved += i64::from(edge.state == Resolution::Resolved);
                    if let Some(target) = edge.target {
                        edges[pending] = [
                            edge.id,
                            edge.fact,
                            edge.source,
                            target,
                            edge.rule,
                            i64::from(edge.state == Resolution::Inferred),
                        ];
                        pending += 1;
                        if pending == BATCH {
                            if insert.execute(rusqlite::params_from_iter(edges.iter().flatten()))?
                                != BATCH
                            {
                                return Err(invalid());
                            }
                            pending = 0;
                        }
                    }
                }
                Resolution::Unresolved | Resolution::Ambiguous => {
                    // Multiple candidates, even in different blocks, count once per fact.
                    let index = usize::try_from(edge.fact / 64).map_err(|_| invalid())?;
                    let word = missing.get_mut(index).ok_or_else(invalid)?;
                    let mask = 1_u64 << (edge.fact % 64);
                    if *word & mask == 0 {
                        totals.unresolved += 1;
                        *word |= mask;
                    }
                }
                Resolution::Candidate => {}
            }
            Ok(())
        })?;
    }
    cancel.check()?;
    if pending != 0 {
        let mut tail = c.prepare("INSERT INTO graph_edges VALUES (?,?,?,?,?,?)")?;
        for edge in &edges[..pending] {
            if tail.execute(*edge)? != 1 {
                return Err(invalid().into());
            }
        }
    }
    Ok(totals)
}

pub(crate) fn verify(c: &Connection) -> Result<()> {
    let mismatch: bool = c.query_row(
        "WITH expected AS MATERIALIZED (
            SELECT id,fact_id,source_id,target_id,rule_id,resolution='inferred' FROM relationship_rows
            WHERE resolution IN ('resolved','inferred') AND target_id IS NOT NULL)
         SELECT EXISTS(SELECT * FROM expected EXCEPT SELECT * FROM graph_edges)
             OR EXISTS(SELECT * FROM graph_edges EXCEPT SELECT * FROM expected)",
        [],
        |row| row.get(0),
    )?;
    if mismatch {
        return Err(Error::operation(
            "graph index differs from relationship evidence",
        ));
    }
    Ok(())
}

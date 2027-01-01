// Purpose: Publish function summaries in sink-first order and propagate only changed outputs.
// Pattern: Incremental materialized view.
// Usage: Analysis invokes refresh after graph edges and labels are current in the writer transaction.
// Related: crates/kodstar-core/src/application/analysis/graph/rules.rs, crates/kodstar-core/src/application/analysis/graph/fixed_point.rs, crates/kodstar-core/src/infrastructure/index/routes.rs.

mod fixed_point;
pub(in crate::application) mod rules;
pub(in crate::application) mod sites;
mod synchronized;

use crate::{
    Cancellation, Error, Result,
    domain::program::{Program, Summary},
};
use prost::Message;
use rayon::prelude::*;
use rules::{Callee, Memo};
use rusqlite::{Connection, params};
use std::collections::BTreeSet;

struct Function {
    id: i64,
    rank: i64,
    region: i64,
    ir: Program,
}

fn decode((id, rank, region, bytes): (i64, i64, i64, Vec<u8>)) -> Result<Function> {
    let ir = Program::read(&bytes)?;
    Ok(Function {
        id,
        rank,
        region,
        ir,
    })
}

// Rank -1 has no usable label. The SQL worklist remains exact without keeping
// an unbounded SCC or adjacency table in memory.
const SCHEDULE:&str="INSERT OR IGNORE INTO flow_queue
    SELECT COALESCE(g.component,-1),COALESCE(g.region,s.id),s.id
    FROM flow_dirty d CROSS JOIN symbols_rows s ON s.id=d.id
    JOIN program_ir p ON p.file_id=s.file_id AND p.local_id=s.local_id
    LEFT JOIN graph_labels g ON g.id=s.id;
    WITH touched AS MATERIALIZED(
        SELECT DISTINCT a.component,a.region FROM flow_dirty d CROSS JOIN graph_labels a ON a.id=d.id
    )
    INSERT OR IGNORE INTO flow_queue
    SELECT q.component,q.region,g.id FROM touched q CROSS JOIN graph_labels g
      ON g.region=q.region AND g.component=q.component
    CROSS JOIN symbols_rows s ON s.id=g.id CROSS JOIN program_ir p ON p.file_id=s.file_id AND p.local_id=s.local_id;
    DELETE FROM flow_dirty;";

fn prepare(c: &Connection, full: bool) -> Result<bool> {
    c.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS flow_dirty(id INTEGER PRIMARY KEY);
        CREATE TEMP TABLE IF NOT EXISTS flow_queue(rank INTEGER,region INTEGER,id INTEGER,
        PRIMARY KEY(region,rank,id)) WITHOUT ROWID;
        DELETE FROM flow_queue; DELETE FROM flow_dirty;",
    )?;
    let disk: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM graph_edges) AND NOT EXISTS(SELECT 1 FROM graph_labels)",
        [],
        |r| r.get(0),
    )?;
    if full || disk {
        // Clear supported relations before re-deriving cycles on deletion.
        c.execute_batch(
            "DELETE FROM function_summary;
            INSERT INTO flow_queue SELECT COALESCE(g.component,-1),COALESCE(g.region,s.id),s.id
            FROM program_ir p JOIN symbols_rows s ON s.file_id=p.file_id AND s.local_id=p.local_id
            LEFT JOIN graph_labels g ON g.id=s.id;",
        )?;
    } else {
        c.execute_batch(
            "INSERT INTO flow_dirty SELECT id FROM dirty_sources
            UNION SELECT s.id FROM (SELECT id FROM changed_files UNION SELECT id FROM body_files) d
              CROSS JOIN symbols_rows s ON s.file_id=d.id;",
        )?;
        c.execute_batch(SCHEDULE)?;
    }
    Ok(disk)
}

fn publish(c: &Connection, id: i64, value: &Summary, propagate: bool) -> Result<()> {
    let bytes = value.encode_to_vec();
    let changed = c
        .prepare_cached(
            "INSERT INTO function_summary VALUES(?1,?2)
        ON CONFLICT(id) DO UPDATE SET outputs=excluded.outputs WHERE outputs<>excluded.outputs",
        )?
        .execute(params![id, bytes])?;
    if propagate && changed != 0 {
        c.prepare_cached(
            "INSERT OR IGNORE INTO flow_dirty SELECT e.source_id
            FROM graph_edges e JOIN facts_rows f ON f.id=e.fact_id
            WHERE e.target_id=?1 AND f.relation IN (SELECT id FROM atoms WHERE value IN ('calls','references'))",
        )?
        .execute([id])?;
    }
    Ok(())
}

pub(super) fn refresh(
    c: &Connection,
    full: bool,
    memo: &Memo,
    jobs: usize,
    budget: usize,
    cancel: &Cancellation,
) -> Result<()> {
    let _span = tracing::info_span!("function_summaries").entered();
    let disk = prepare(c, full)?;
    let mut pool = None;
    let mut batch = c.prepare(
        "SELECT q.id,q.rank,q.region,p.body FROM flow_queue q
        CROSS JOIN symbols_rows s ON s.id=q.id
        CROSS JOIN program_ir p ON p.file_id=s.file_id AND p.local_id=s.local_id
        ORDER BY q.region,q.rank,q.id",
    )?;
    // On the cold sink-first pass no callee in this connected component
    // can publish a write until the first local store or recursive component.
    let mut writing_region = None;
    let mut remove = c.prepare("DELETE FROM flow_queue WHERE (region,rank,id)<=(?,?,?)")?;
    let mut discard = c.prepare("DELETE FROM flow_dirty WHERE id=?")?;
    loop {
        cancel.check()?;
        let mut rows = batch.query([])?;
        let mut inputs = Vec::new();
        let mut previous = None;
        let mut size = 0;
        while let Some(row) = rows.next()? {
            let rank: i64 = row.get(1)?;
            let region: i64 = row.get(2)?;
            if previous != Some((rank, region)) && (inputs.len() >= 256 || size >= budget / 4) {
                break;
            }
            let body: Vec<u8> = row.get(3)?;
            size += body.len() + 128;
            inputs.push((row.get(0)?, rank, region, body));
            previous = Some((rank, region));
            if size > budget {
                if disk || inputs.len() == 1 {
                    return Err(Error::operation(
                        "function transfer exceeds the analysis budget",
                    ));
                }
                // Restart once using single-function monotone propagation.
                drop(rows);
                drop(batch);
                c.execute_batch("DELETE FROM graph_labels;")?;
                return refresh(c, true, memo, jobs, budget.max(65536), cancel);
            }
        }
        drop(rows);
        if inputs.is_empty() {
            break;
        }
        let mut functions: Vec<Function> = if jobs > 1 && size >= 128 * 1024 && inputs.len() > 32 {
            if pool.is_none() {
                pool = Some(
                    rayon::ThreadPoolBuilder::new()
                        .num_threads(jobs.min(8))
                        .build()
                        .map_err(|e| Error::caused_by("create function analysis workers", e))?,
                );
            }
            match &pool {
                Some(p) => {
                    p.install(|| inputs.into_par_iter().map(decode).collect::<Result<_>>())?
                }
                None => return Err(Error::operation("missing analysis workers")),
            }
        } else {
            inputs.into_iter().map(decode).collect::<Result<_>>()?
        };
        let mut block = sites::Block::load(c, &functions, budget / 2, cancel)?;
        for group in functions.chunk_by_mut(|a, b| a.rank == b.rank && a.region == b.region) {
            cancel.check()?;
            let mut members = BTreeSet::new();
            if group.len() > 1 {
                members.extend(group.iter().map(|f| f.id));
            }
            let mut recursive = Vec::new();
            let group_size = group.len();
            for f in group.iter_mut() {
                let terms = if f.ir.exit_stores.is_empty() {
                    std::mem::take(&mut f.ir.returns)
                        .into_iter()
                        .map(|t| (String::new(), t))
                        .collect::<Vec<_>>()
                } else {
                    f.ir.exports().map(|(p, t)| (p, t.clone())).collect()
                };
                if members.is_empty() && terms.iter().any(|(_, t)| !t.through.is_empty()) {
                    members.insert(f.id);
                }
                if full && !disk && group_size == 1 && writing_region != Some(f.region) {
                    f.ir.relays.clear();
                }
                let calls = block.bindings(
                    c,
                    f.id,
                    &members,
                    terms.iter().map(|(_, term)| term),
                    std::mem::take(&mut f.ir.arguments),
                    Some(&f.ir),
                )?;
                if let Some(key) =
                    f.ir.producer
                        .and_then(|site| calls.targets.constants.get(&site))
                {
                    f.ir.constant.clone_from(key);
                }
                if terms.is_empty()
                    && f.ir.producer.is_some_and(|site| {
                        matches!(calls.sites.get(&site), None | Some(Callee::Missing))
                    })
                {
                    f.ir.partial = true;
                }
                if members.len() > 1
                    || calls
                        .sites
                        .values()
                        .any(|v| matches!(v, Callee::Internal(_)))
                {
                    recursive.push((
                        f.id,
                        f.ir.partial,
                        terms,
                        calls,
                        std::mem::take(&mut f.ir.overwritten),
                    ));
                } else {
                    let mut summary = if full || calls.sites.is_empty() {
                        rules::tabulate(&terms, &calls)
                    } else {
                        memo.update(f.id, terms, calls)?
                    };
                    summary.partial |= f.ir.partial;
                    if !summary.partial {
                        summary.constant = std::mem::take(&mut f.ir.constant);
                    }
                    summary.overwritten.append(&mut f.ir.overwritten);
                    summary.overwritten.sort_unstable();
                    summary.overwritten.dedup();
                    if !summary.overwritten.is_empty()
                        || summary.effects.iter().any(|e| !e.port.is_empty())
                    {
                        writing_region = Some(f.region);
                    }
                    publish(c, f.id, &summary, disk || !full)?;
                    block.remember(f.id, summary);
                }
            }
            if !recursive.is_empty() {
                writing_region = Some(group[0].region);
                for (id, summary) in fixed_point::solve(recursive, cancel)? {
                    publish(c, id, &summary, disk || !full)?;
                    block.remember(id, summary);
                }
            }
            // The whole component was solved simultaneously, including
            // all internal recursive calls. Only its callers can be stale.
            if disk || !full {
                for f in group.iter() {
                    discard.execute([f.id])?;
                }
            }
        }
        // Newly discovered callers enter the queue only after the entire
        // ordered prefix is consumed. One range delete retires that prefix.
        if let Some(last) = functions.last() {
            remove.execute(params![last.region, last.rank, last.id])?;
        }
        if disk || !full {
            c.execute_batch(SCHEDULE)?;
        }
    }
    Ok(())
}

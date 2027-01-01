// Purpose: 관계·파일 연결 행 구성과 sink 전송.
// Pattern: Simple Module.
// Usage: 조회 조정자가 선택한 결과 집합을 전달.
// Related: crates/kodstar-core/src/application/query/mod.rs, crates/kodstar-core/src/application/query/selection.rs.

mod evidence;
pub(super) mod rows;
use rusqlite::{Connection, params};

use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::Result;
use crate::domain::query::QueryOptions;
use crate::domain::relations::Direction;
use crate::domain::results::{FileConnection, QueryRow, QuerySink, QuerySummary};
use crate::infrastructure::cache::paths::{encoding, path_from_bytes};

use super::{reached, traversal::setup};

const PREFETCH_AFTER: u64 = 128;
const POINT_LOOKUP_LIMIT: usize = 128;

pub(super) fn stream_relationships(
    connection: &Connection,
    sites: bool,
    impact: bool,
    limit: Option<usize>,
    cancel: &Cancellation,
    sink: &mut dyn QuerySink,
    summary: &mut QuerySummary,
) -> Result<()> {
    // q_edges is unique by (id, direction) and each ID denotes one use site.
    // Preserve the grouped query's final tie order without aggregating singleton groups.
    let (projection, grouping, order) = if sites {
        ("r.id,q.direction,q.depth,1", "", "q.depth")
    } else {
        (
            "MIN(r.id),q.direction,MIN(q.depth),COUNT(*)",
            "GROUP BY r.source_id,r.target_id,r.external_key,f.relation,r.resolution,q.direction,f.condition,f.type_only,r.rule",
            "MIN(q.depth)",
        )
    };
    let last = if sites {
        "f.start_byte,r.id"
    } else {
        "MIN(f.start_byte)"
    };
    // SQLite has no cardinality estimate for the temporary selection. For a few
    // edges use the packed ID index. For a large selection let it scan blocks
    // sequentially instead of repeatedly decoding the same block for each ID.
    let selected: usize = connection.query_row(
        "SELECT COUNT(*) FROM (SELECT 1 FROM q_edges LIMIT ?1)",
        [POINT_LOOKUP_LIMIT + 1],
        |row| row.get(0),
    )?;
    if selected == 0 {
        return Ok(());
    }
    let join = if selected <= POINT_LOOKUP_LIMIT
        && connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM relation_blocks LIMIT 1 OFFSET ?1)",
            [selected],
            |row| row.get::<_, bool>(0),
        )? {
        "CROSS JOIN"
    } else {
        "JOIN"
    };
    let mut statement = connection.prepare(&format!(
        "SELECT {projection} FROM q_edges q
         {join} q_links r ON r.id=q.id
         CROSS JOIN facts f ON f.id=r.fact_id
         CROSS JOIN query_nodes s ON s.id=r.source_id
         LEFT JOIN query_nodes t ON t.id=r.target_id
         {grouping}
         ORDER BY {order},f.relation,COALESCE(t.path,s.path),COALESCE(t.line,s.line),
                  COALESCE(t.qualified_name,s.qualified_name),q.direction,{last} LIMIT ?1"
    ))?;
    let mut reader = rows::Reader::new(connection)?;
    let mut paths = impact.then(|| evidence::Paths::new(connection));
    let mut rows = statement.query([super::sql_limit(limit)])?;
    let mut batch = Vec::with_capacity(32);
    loop {
        if limit.is_some_and(|limit| summary.result_count >= limit as u64) {
            if rows.next()?.is_some() {
                cancel.check()?;
                reached(limit, summary);
            }
            break;
        }
        batch.clear();
        let remaining = limit.map_or(32, |limit| {
            limit.saturating_sub(summary.result_count as usize).min(32)
        });
        for _ in 0..remaining {
            let Some(row) = rows.next()? else { break };
            cancel.check()?;
            let direction: String = row.get(1)?;
            batch.push((
                row.get::<_, i64>(0)?,
                if direction == "in" { "in" } else { "out" },
                row.get::<_, usize>(2)?,
                row.get::<_, u64>(3)?,
            ));
        }
        if batch.is_empty() {
            break;
        }
        // Amortize batch statement preparation only after a sufficiently long stream.
        if summary.result_count >= PREFETCH_AFTER {
            let ids: Vec<_> = batch.iter().map(|row| row.0).collect();
            reader.prefetch(&ids, cancel)?;
        }
        for &(id, direction, depth, count) in &batch {
            cancel.check()?;
            let mut relationship = reader.read(id, direction, depth, count)?;
            if let Some(paths) = &mut paths {
                paths.annotate(&mut relationship)?
            }
            sink.row(&QueryRow::Relationship(Box::new(relationship)))?;
            summary.result_count += 1;
        }
    }
    Ok(())
}

pub(super) fn files(
    connection: &Connection,
    file: i64,
    options: &QueryOptions,
    limit: Option<usize>,
    cancel: &Cancellation,
    sink: &mut super::scope::Output<'_>,
    summary: &mut QuerySummary,
) -> Result<()> {
    setup(connection, options, false)?;
    let direction = match options.direction.unwrap_or(Direction::Both) {
        Direction::Out => "out",
        Direction::In => "in",
        Direction::Both | Direction::Undirected => "both",
    };
    let mut statement = connection.prepare(
        "SELECT other.display_path,other.path,f.relation,'out' AS direction,COUNT(DISTINCT r.id),other.id
         FROM q_allowed r
         JOIN facts f ON f.id=r.fact_id JOIN symbol_identities g ON g.canonical_id=r.target_id JOIN symbols t ON t.id=g.symbol_id
         JOIN files other ON other.id=t.file_id
         WHERE f.file_id=?1 AND t.file_id<>?1 AND ?2 IN ('out','both')
         GROUP BY other.id,f.relation
         UNION ALL
         SELECT other.display_path,other.path,f.relation,'in' AS direction,COUNT(DISTINCT r.id),other.id
         FROM q_allowed r
         JOIN facts f ON f.id=r.fact_id JOIN symbol_identities g ON g.canonical_id=r.target_id JOIN symbols t ON t.id=g.symbol_id
         JOIN files other ON other.id=f.file_id
         WHERE t.file_id=?1 AND f.file_id<>?1 AND ?2 IN ('in','both')
         GROUP BY other.id,f.relation
         ORDER BY 3,2,4 LIMIT ?3",
    )?;
    let mut rows = statement.query(params![file, direction, super::sql_limit(limit)])?;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        if reached(limit, summary) {
            break;
        }
        sink.file(connection, row.get(5)?)?;
        let raw: Vec<u8> = row.get(1)?;
        let direction: String = row.get(3)?;
        sink.row(&QueryRow::File(FileConnection {
            file: row.get(0)?,
            path_encoding: encoding(&path_from_bytes(&raw)?),
            direction: if direction == "out" { "out" } else { "in" },
            relation: row.get(2)?,
            count: row.get(4)?,
        }))?;
        summary.result_count += 1;
    }
    Ok(())
}

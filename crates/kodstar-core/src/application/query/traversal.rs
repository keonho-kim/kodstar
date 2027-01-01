// Purpose: 관계 필터와 메모리·디스크 탐색의 순서·한도 조정.
// Pattern: Coordinator.
// Usage: 조회 조정자가 선택한 방향과 한도 전달.
// Related: crates/kodstar-core/src/application/query/mod.rs, crates/kodstar-core/src/application/query/traversal/memory.rs, crates/kodstar-core/src/application/query/traversal/disk.rs.

mod disk;
mod graph;
pub(super) mod impact;
mod memory;
mod order;
mod path_neighbors;
pub(super) mod shortcut;
#[cfg(test)]
mod tests;
mod undirected;
mod visited;

use crate::infrastructure::index::cached::Sql;
use rusqlite::{Connection, OptionalExtension, params};
use visited::Visited;

use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, Result};
use crate::domain::query::QueryOptions;
use crate::domain::relations::Direction;
use crate::domain::results::QuerySummary;

// DDL rolled back at the end of a read invalidates SQLite's parsed schema.
// Keep only the empty default layout across requests. Rows and nondefault
// views are always transaction-local, including when a query fails.
pub(in crate::application) fn prepare_reader(c: &Connection, query: &crate::Query) -> Result<()> {
    use crate::Query;
    match query {
        Query::Symbols { .. }
        | Query::Flow { .. }
        | Query::Search { .. }
        | Query::Overview
        | Query::Unused => {
            return Ok(());
        }
        Query::RankedSearch { .. } => c.execute_batch(super::search::ranked::TERMS)?,
        Query::Path { .. } => path_neighbors::prepare(c)?,
        _ => {}
    }
    if !prepared(c)? {
        tables(c)?;
        views(c, &QueryOptions::default(), false)?;
    }
    Ok(())
}

fn prepared(c: &Connection) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_temp_schema WHERE name='q_seeds')",
        [],
        |r| r.get(0),
    )?)
}

pub(super) fn setup(connection: &Connection, options: &QueryOptions, explain: bool) -> Result<()> {
    if !prepared(connection)? {
        tables(connection)?;
        views(connection, options, explain)?;
    } else if explain || options.evidence != crate::Evidence::Standard || options.include_external {
        connection.execute_batch("DROP VIEW temp.q_allowed; DROP VIEW temp.q_links;")?;
        views(connection, options, explain)?;
    }
    for relation in &options.relations {
        connection.execute(
            "INSERT OR IGNORE INTO q_relations VALUES(?1)",
            [relation.as_str()],
        )?;
    }
    Ok(())
}

fn tables(connection: &Connection) -> Result<()> {
    crate::infrastructure::index::adjacency::prepare(connection)?;
    connection.execute_batch("CREATE TEMP TABLE q_seeds(id INTEGER PRIMARY KEY);
        CREATE TEMP TABLE q_edges(id INTEGER, direction TEXT, depth INTEGER, PRIMARY KEY(id,direction));
        CREATE TEMP TABLE q_frontier(id INTEGER,direction TEXT,depth INTEGER,parent INTEGER,via INTEGER,file_path BLOB,line INTEGER,column_byte INTEGER,name TEXT,PRIMARY KEY(id,direction));
        CREATE INDEX q_frontier_next ON q_frontier(depth,file_path,line,column_byte,name,direction);
        CREATE TEMP TABLE q_seen(id INTEGER,direction TEXT,depth INTEGER,parent INTEGER,via INTEGER,PRIMARY KEY(id,direction));
        CREATE TEMP TABLE q_relations(name TEXT PRIMARY KEY);")?;
    Ok(())
}

fn views(connection: &Connection, options: &QueryOptions, explain: bool) -> Result<()> {
    use crate::Evidence;
    // The default and strict scans seek directly in the indexed projection.
    // Decoding the evidence blocks is only needed for broader queries.
    let (links, states) = match (explain, options.evidence, options.include_external) {
        (true, _, _) => ("relationships", "1"),
        (false, Evidence::Strict, false) => ("resolved_links", "1"),
        (false, Evidence::Standard, false) => ("graph_links", "1"),
        (false, Evidence::Strict, true) => ("relationships", "r.resolution='resolved'"),
        (false, Evidence::Standard, true) => {
            ("relationships", "r.resolution IN ('resolved','inferred')")
        }
        (false, Evidence::All, _) => ("relationships", "r.resolution<>'unresolved'"),
    };
    let external = if options.include_external || explain {
        "1"
    } else {
        "r.target_id IS NOT NULL"
    };
    connection.execute_batch(&format!(
        "CREATE TEMP VIEW q_links AS SELECT * FROM {links};
         CREATE TEMP VIEW q_allowed AS
         SELECT r.id,r.fact_id,r.source_id,r.target_id,r.external_key,f.relation,f.start_byte
         FROM q_links r CROSS JOIN facts f ON f.id=r.fact_id
         WHERE {states} AND {external}
           AND ((NOT EXISTS(SELECT 1 FROM q_relations) AND f.relation NOT IN ('defines','contains'))
                OR f.relation IN (SELECT name FROM q_relations));"
    ))?;
    Ok(())
}

pub(super) fn members(connection: &Connection) -> Result<()> {
    // Walk only reachable declarations. Aliases can each own members, and
    // UNION deduplicates both cycles and members shared by several seeds.
    connection.execute_batch(
        "WITH RECURSIVE members(id) AS (
        SELECT id FROM q_seeds
        UNION SELECT s.id FROM members m CROSS JOIN symbols_rows s ON s.owner_id=m.id
        UNION SELECT a.symbol_id FROM members m CROSS JOIN symbol_aliases a ON a.canonical_id=m.id
        UNION SELECT a.canonical_id FROM members m CROSS JOIN symbol_aliases a ON a.symbol_id=m.id
      ) INSERT OR IGNORE INTO q_seeds SELECT id FROM members;",
    )?;
    canonical_seeds(connection)?;
    Ok(())
}

pub(super) struct Limits {
    pub maximum: Option<usize>,
    pub memory_bytes: usize,
}

pub(super) fn traverse(
    connection: &Connection,
    direction: Direction,
    depth: Option<usize>,
    limits: Limits,
    cancel: &Cancellation,
    summary: &mut QuerySummary,
    target: Option<i64>,
) -> Result<()> {
    let sql = Sql::new(connection)?;
    let connection = &sql;
    canonical_seeds(connection)?;
    if target.is_some() {
        path_neighbors::prepare(connection)?;
    }
    if direction == Direction::Undirected {
        let target =
            target.ok_or_else(|| Error::operation("undirected path requires a destination"))?;
        return undirected::run(connection, depth, &limits, cancel, summary, target);
    }
    let mut visited = Visited::new(connection, limits.memory_bytes / 3, cancel);
    let mut seeds=connection.cached_prepare("SELECT s.id FROM q_seeds q JOIN query_nodes s ON s.id=q.id ORDER BY s.path,s.line,s.column_byte,s.qualified_name")?;
    for seed in seeds.query_map([], |row| row.get::<_, i64>(0))? {
        let seed = seed?;
        if !visited.admit(Some(seed), None, limits.maximum, summary)? {
            break;
        }
        for current in ["out", "in"] {
            if direction == Direction::Out && current == "in"
                || direction == Direction::In && current == "out"
            {
                continue;
            }
            if visited.enqueue(seed, current)? {
                connection.cached_execute("INSERT OR IGNORE INTO q_frontier SELECT s.id,?1,0,NULL,NULL,s.path,s.line,s.column_byte,s.qualified_name FROM query_nodes s WHERE s.id=?2",params![current,seed])?;
            }
        }
    }
    if !memory::run(
        connection,
        depth,
        &limits,
        &mut visited,
        cancel,
        summary,
        target,
    )? {
        disk::run(
            connection,
            depth,
            &limits,
            &mut visited,
            cancel,
            summary,
            target,
        )?;
    }
    Ok(())
}

fn canonical_seeds(connection: &Connection) -> Result<()> {
    // Non-aliases already map to themselves. Expanding symbol_identities here
    // scans the whole symbol table even for a single seed.
    connection.execute_batch(
        "INSERT OR IGNORE INTO q_seeds
         SELECT a.canonical_id FROM q_seeds q CROSS JOIN symbol_aliases a ON a.symbol_id=q.id;
         DELETE FROM q_seeds WHERE EXISTS(SELECT 1 FROM symbol_aliases a WHERE a.symbol_id=q_seeds.id);",
    )?;
    Ok(())
}

pub(super) fn restrict_to_path(
    connection: &Connection,
    target: i64,
    mode: Direction,
) -> Result<()> {
    // Only the predecessor chain contributes edges to a path query.
    connection.execute("DELETE FROM q_edges", [])?;
    let mut predecessor = connection.prepare(
        "SELECT parent,via,direction,depth FROM q_seen
         WHERE id=?1 AND (?2 IS NULL OR direction=?2) ORDER BY depth,direction LIMIT 1",
    )?;
    let mut append = connection.prepare("INSERT OR IGNORE INTO q_edges VALUES(?1,?2,?3)")?;
    let mut current = target;
    let mut direction: Option<String> = None;
    loop {
        let step = predecessor
            .query_row(params![current, direction], |row| {
                Ok((
                    row.get::<_, Option<i64>>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, usize>(3)?,
                ))
            })
            .optional()?;
        let Some((parent, edge, current_direction, depth)) = step else {
            connection.execute("DELETE FROM q_edges", [])?;
            return Ok(());
        };
        if let Some(edge) = edge {
            append.execute(params![edge, current_direction, depth])?;
        }
        let Some(parent) = parent else { break };
        current = parent;
        if mode != Direction::Undirected {
            direction = Some(current_direction);
        }
    }
    Ok(())
}

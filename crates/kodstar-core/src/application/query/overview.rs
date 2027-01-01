// Purpose: 한 인덱스 세대의 모듈·관계·주요 객체를 제한된 범위에서 집계.
// Pattern: Streaming Query.
// Usage: query 조정자가 Overview 요청을 같은 읽기 transaction에서 실행.
// Related: crates/kodstar-core/src/application/query/overview/cycles.rs, crates/kodstar-core/src/application/query/relationships/rows.rs.

mod cycles;

use std::path::Path;

use rusqlite::{Connection, params};

use crate::application::workspace::settings::Settings;
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::Result,
    query::QueryOptions,
    results::{OverviewPath, OverviewRow, QueryRow, QuerySink, QuerySummary},
};
use crate::infrastructure::{
    cache::paths::{encoding, path_bytes, path_from_bytes},
    index,
};

pub(super) fn run(
    connection: &Connection,
    settings: &Settings,
    options: &QueryOptions,
    cancel: &Cancellation,
    sink: &mut dyn QuerySink,
    summary: &mut QuerySummary,
) -> Result<()> {
    let maximum = options
        .max_nodes
        .resolve(settings.max_nodes)
        .unwrap_or(usize::MAX);
    let budget = settings.memory_budget / 512;
    let files = maximum.min(budget);
    let edges = budget;
    let limit = options.limit.resolve(settings.limit);
    connection.execute_batch(
        "CREATE TEMP TABLE overview_files(id INTEGER PRIMARY KEY,module BLOB NOT NULL,package INTEGER);
         CREATE TEMP TABLE overview_edges(id INTEGER PRIMARY KEY,src INTEGER,dst INTEGER,
               source_file INTEGER,target_file INTEGER,relation TEXT);",
    )?;
    let all_files = read_files(connection, files, cancel, summary)?;
    read_edges(connection, all_files, edges, summary)?;
    let mut modules = connection.prepare(
        "SELECT module,COUNT(*) FROM overview_files GROUP BY module ORDER BY COUNT(*) DESC,module",
    )?;
    let mut deps = connection.prepare(BOUNDARIES)?;
    let mut hubs = connection.prepare(HUBS)?;
    let mut modules = modules.query([])?;
    let mut deps = deps.query([])?;
    let mut hubs = hubs.query([])?;
    let mut cycles = cycles::groups(connection, cancel)?;
    let mut sites = super::relationships::rows::Reader::new(connection)?;
    let mut symbols = index::reader::SymbolReader::new(connection)?;
    // A long directory list must not push every dependency and cycle out
    // of the first page. Each cursor contributes at most one row per round.
    loop {
        let first = summary.result_count;
        let mut emit = |row| -> Result<bool> {
            cancel.check()?;
            if super::reached(limit, summary) {
                return Ok(false);
            }
            sink.row(&QueryRow::Overview(Box::new(row)))?;
            summary.result_count += 1;
            Ok(true)
        };
        if let Some(row) = modules.next()? {
            let path = path_from_bytes(&row.get::<_, Vec<u8>>(0)?)?;
            if !emit(OverviewRow::Module {
                path: path.to_string_lossy().into_owned(),
                path_encoding: encoding(&path),
                files: row.get(1)?,
            })? {
                break;
            }
        }
        if let Some(row) = deps.next()?
            && !emit(boundary(row, &mut sites)?)?
        {
            break;
        }
        if let Some(row) = hubs.next()?
            && !emit(OverviewRow::Hub {
                symbol: Box::new(symbols.load(row.get(0)?)?),
                incoming: row.get(1)?,
            })?
        {
            break;
        }
        if let Some(group) = cycles.next()
            && !emit(group?)?
        {
            break;
        }
        if summary.result_count == first {
            break;
        }
    }
    Ok(())
}

fn read_files(
    connection: &Connection,
    maximum: usize,
    cancel: &Cancellation,
    summary: &mut QuerySummary,
) -> Result<bool> {
    let mut statement = connection.prepare(
        "SELECT id,path,package FROM files_rows WHERE status IN
           (SELECT id FROM atoms WHERE value IN ('analyzed','auxiliary')) ORDER BY path LIMIT ?1",
    )?;
    let mut insert = connection.prepare("INSERT INTO overview_files VALUES(?1,?2,?3)")?;
    let mut rows = statement.query([super::sql_limit(Some(maximum))])?;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        if summary.visited_count >= maximum as u64 {
            summary.truncate("overview_file_limit");
            return Ok(false);
        }
        let path = path_from_bytes(&row.get::<_, Vec<u8>>(1)?)?;
        let module = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        insert.execute(params![
            row.get::<_, i64>(0)?,
            path_bytes(module),
            row.get::<_, Option<i64>>(2)?
        ])?;
        summary.visited_count += 1;
    }
    Ok(true)
}

fn read_edges(
    connection: &Connection,
    all_files: bool,
    maximum: usize,
    summary: &mut QuerySummary,
) -> Result<()> {
    let sources = if all_files {
        "resolved_links r"
    } else {
        "(SELECT DISTINCT block.source_id FROM overview_files f
          JOIN relation_blocks block ON block.file_id=f.id) s
         CROSS JOIN resolved_links r ON r.source_id=s.source_id"
    };
    let inserted = connection.execute(
        &format!(
            "INSERT INTO overview_edges
             SELECT r.id,r.source_id,r.target_id,a.id,b.id,rel.value
             FROM {sources} CROSS JOIN facts_rows f ON f.id=r.fact_id
             CROSS JOIN atoms rel ON rel.id=f.relation
             CROSS JOIN overview_files a ON a.id=f.file_id
             CROSS JOIN symbols_rows t ON t.id=r.target_id
             CROSS JOIN overview_files b ON b.id=t.file_id
             WHERE r.resolution='resolved' AND rel.value NOT IN ('defines','contains') LIMIT ?1"
        ),
        [super::sql_limit(Some(maximum))],
    )?;
    if inserted > maximum {
        summary.truncate("overview_edge_limit");
    }
    Ok(())
}

const BOUNDARIES: &str = "WITH boundaries AS (
            SELECT 0 AS kind,NULL AS from_package,NULL AS to_package,e.relation,
                   COUNT(*) AS count,MIN(e.id) AS witness
            FROM overview_edges e JOIN overview_files a ON a.id=e.source_file
            JOIN overview_files b ON b.id=e.target_file WHERE a.module<>b.module
            GROUP BY a.module,b.module,e.relation
            UNION ALL
            SELECT 1,a.package,b.package,e.relation,COUNT(*),MIN(e.id)
            FROM overview_edges e JOIN overview_files a ON a.id=e.source_file
            JOIN overview_files b ON b.id=e.target_file WHERE a.package<>b.package
            GROUP BY a.package,b.package,e.relation
         )
         SELECT a.module,b.module,g.relation,g.count,g.witness,p.value,t.value
         FROM boundaries g JOIN overview_edges e ON e.id=g.witness
         JOIN overview_files a ON a.id=e.source_file JOIN overview_files b ON b.id=e.target_file
         LEFT JOIN atoms p ON p.id=g.from_package LEFT JOIN atoms t ON t.id=g.to_package
         ORDER BY g.count DESC,g.kind,a.module,b.module,p.value,t.value,g.relation";

const HUBS: &str = "WITH totals AS (
           SELECT dst,COUNT(DISTINCT src) incoming FROM overview_edges WHERE src<>dst GROUP BY dst
         )
         SELECT s.id,t.incoming FROM totals t JOIN symbols_rows s ON s.id=t.dst
         JOIN files_rows f ON f.id=s.file_id JOIN atoms q ON q.id=s.qualified_id
         WHERE s.kind_value<>(SELECT id FROM atoms WHERE value='file')
         ORDER BY t.incoming DESC,f.path,s.line,s.column_byte,q.value,s.identity";

fn boundary(
    row: &rusqlite::Row<'_>,
    reader: &mut super::relationships::rows::Reader<'_>,
) -> Result<OverviewRow> {
    let from = path_from_bytes(&row.get::<_, Vec<u8>>(0)?)?;
    let to = path_from_bytes(&row.get::<_, Vec<u8>>(1)?)?;
    let site = reader.site(row.get(4)?)?;
    let relation = row.get(2)?;
    let count = row.get(3)?;
    if let (Some(from_package), Some(to_package)) = (row.get(5)?, row.get(6)?) {
        Ok(OverviewRow::PackageDependency {
            from_package,
            to_package,
            relation,
            count,
            site,
            from: OverviewPath {
                path: from.to_string_lossy().into_owned(),
                path_encoding: encoding(&from),
            },
            to: OverviewPath {
                path: to.to_string_lossy().into_owned(),
                path_encoding: encoding(&to),
            },
        })
    } else {
        Ok(OverviewRow::ModuleDependency {
            from: from.to_string_lossy().into_owned(),
            from_encoding: encoding(&from),
            to: to.to_string_lossy().into_owned(),
            to_encoding: encoding(&to),
            relation,
            count,
            site,
        })
    }
}

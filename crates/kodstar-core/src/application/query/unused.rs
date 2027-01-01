// Purpose: 외부에서 사용될 수 있는 루트로부터 도달하지 않는 내부 함수 후보를 찾는다.
// Pattern: Mark and Sweep.
// Usage: 프로젝트 조회가 하나의 읽기 세대에서 요청하며 소스는 실행하지 않는다.
// Related: crates/kodstar-core/src/infrastructure/parse/declaration_metadata.rs, crates/kodstar-core/src/application/query/mod.rs.

use super::{reached, sql_limit};
use crate::{
    Cancellation, OverviewRow, QueryOptions, QueryRow, QuerySink, QuerySummary, Result, Settings,
    infrastructure::index::reader::SymbolReader,
};
use rusqlite::Connection;

pub(super) fn run(
    db: &Connection,
    settings: &Settings,
    options: &QueryOptions,
    cancel: &Cancellation,
    sink: &mut dyn QuerySink,
    summary: &mut QuerySummary,
) -> Result<()> {
    cancel.check()?;
    let budget = settings.memory_budget / 512;
    let maximum = options
        .max_nodes
        .resolve(settings.max_nodes)
        .unwrap_or(budget)
        .min(budget);
    let limit = options.limit.resolve(settings.limit);
    // Keep uncertain entry points outside the candidate set. An omitted
    // function is a live root, so a smaller budget cannot create orphans.
    db.execute_batch("CREATE TEMP TABLE unused_pool(id INTEGER PRIMARY KEY);
        CREATE TEMP TABLE unused_edges(src INTEGER,dst INTEGER,PRIMARY KEY(src,dst)) WITHOUT ROWID;
        CREATE TEMP TABLE unused_protected(file INTEGER,name INTEGER,PRIMARY KEY(file,name)) WITHOUT ROWID;
        INSERT OR IGNORE INTO unused_protected
          SELECT file_id,COALESCE(imported_name,0) FROM bindings_rows
          WHERE (imported_name IS NOT NULL OR kind=(SELECT id FROM atoms WHERE value='function_value'))
            AND kind IN
              (SELECT id FROM atoms WHERE value IN ('export','export_type','python_all_entry','function_value'));")?;
    // Atom IDs are positive. A zero name protects an entire file when
    // value collection hit its scratch limit. Report the missing scope.
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM unused_protected WHERE name=0)",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        summary.truncate("unused_value_limit");
    }
    let count = db.execute(
        "INSERT INTO unused_pool
         SELECT s.id FROM symbols_rows s
         CROSS JOIN files_rows f ON f.id=s.file_id
         CROSS JOIN atoms n ON n.id=s.name
         WHERE s.condition IS NULL
           AND s.kind_value IN (SELECT id FROM atoms WHERE value IN ('function','method'))
           AND CASE
             WHEN s.language=(SELECT id FROM atoms WHERE value='ruby') THEN
               n.value NOT IN ('initialize','method_missing','respond_to_missing?','inherited')
               AND (SELECT b.module_name FROM bindings_rows b
                    WHERE b.file_id=s.file_id AND b.scope_id=s.scope_id AND b.start_byte<s.start_byte
                      AND b.name_key=(SELECT id FROM atoms WHERE value='@ruby-lookup')
                      AND b.kind=(SELECT id FROM atoms WHERE value='ruby_lookup_barrier')
                      AND b.module_name IN (SELECT id FROM atoms WHERE value IN ('private','public','protected'))
                    ORDER BY b.start_byte DESC LIMIT 1)=(SELECT id FROM atoms WHERE value='private')
             WHEN s.language=(SELECT id FROM atoms WHERE value='commonlisp') THEN
               s.kind_value=(SELECT id FROM atoms WHERE value='function')
               AND EXISTS(SELECT 1 FROM bindings_rows b WHERE b.file_id=s.file_id AND b.scope_id=s.scope_id
                    AND b.kind=(SELECT id FROM atoms WHERE value='lisp_scope_package')
                    AND (f.package,b.module_name) IN (SELECT pf.package,d.module_name
                      FROM bindings_rows d JOIN files_rows pf ON pf.id=d.file_id
                      WHERE d.kind=(SELECT id FROM atoms WHERE value='lisp_pkg_def'))
                    AND (f.package,b.module_name,s.name_key) NOT IN (SELECT pf.package,e.module_name,e.imported_name
                      FROM bindings_rows e JOIN files_rows pf ON pf.id=e.file_id
                      WHERE e.kind=(SELECT id FROM atoms WHERE value='lisp_pkg_export')))
             ELSE NOT s.exported AND (
                  s.language IN (SELECT id FROM atoms WHERE value IN ('java','csharp','php','kotlin','scala'))
                  OR (s.kind_value=(SELECT id FROM atoms WHERE value='function')
                     AND (s.scope_id=0 OR s.language=(SELECT id FROM atoms WHERE value='elixir'))))
           END
           AND n.value NOT IN ('main','Main','init','init/1','main/1','module_info/0','module_info/1')
           AND n.value NOT GLOB 'test_*' AND n.value NOT GLOB '__*'
           AND n.value NOT LIKE '%:%' AND n.value NOT GLOB '<*'
           AND s.file_id NOT IN (SELECT file FROM unused_protected WHERE name=0)
           AND NOT EXISTS(SELECT 1 FROM unused_protected x WHERE x.file=s.file_id AND x.name=s.name)
           AND NOT EXISTS(SELECT 1 FROM symbol_aliases a WHERE a.symbol_id=s.id)
           AND NOT EXISTS(SELECT 1 FROM symbol_aliases a WHERE a.canonical_id=s.id)
           AND s.file_id NOT IN (SELECT file_id FROM diagnostics WHERE file_id IS NOT NULL
             AND code NOT IN ('unsupported_input','source_syntax_recovered','native_macro_model'))
         ORDER BY f.path,s.start_byte,s.id LIMIT ?1",
        [sql_limit(Some(maximum))])?;
    if count > maximum {
        // The last inserted ID is not necessarily the last file in path order.
        db.execute(
            "DELETE FROM unused_pool WHERE id=(SELECT p.id FROM unused_pool p
            CROSS JOIN symbols_rows s ON s.id=p.id CROSS JOIN files_rows f ON f.id=s.file_id
            ORDER BY f.path DESC,s.start_byte DESC,s.id DESC LIMIT 1)",
            [],
        )?;
        summary.truncate("unused_scan_limit");
    }
    summary.visited_count = count.min(maximum) as u64;
    if count == 0 {
        return Ok(());
    }
    // Look up uses by target, including uncertain ones. A possible use
    // roots the target even if its caller also appears private.
    let edges = db.execute(
        "INSERT OR IGNORE INTO unused_edges
         SELECT DISTINCT CASE WHEN r.resolution IN ('resolved','inferred') THEN r.source_id ELSE 0 END,p.id
         FROM unused_pool p CROSS JOIN relationships r ON r.target_id=p.id
         CROSS JOIN facts_rows u ON u.id=r.fact_id
         WHERE u.relation NOT IN (SELECT id FROM atoms WHERE value IN ('defines','contains')) LIMIT ?1",
        [sql_limit(Some(budget))])?;
    if edges > budget {
        summary.truncate("unused_edge_limit");
        return Ok(());
    }
    cancel.check()?;
    // UNION computes the least fixed point, including recursive cycles,
    // without enumerating paths. All work tables share the read transaction.
    db.execute_batch(
        "WITH RECURSIVE live(id) AS (
        SELECT e.dst FROM unused_edges e LEFT JOIN unused_pool p ON p.id=e.src WHERE p.id IS NULL
        UNION
        SELECT e.dst FROM live l CROSS JOIN unused_edges e ON e.src=l.id
    ) DELETE FROM unused_pool WHERE id IN (SELECT id FROM live);
    CREATE INDEX unused_in ON unused_edges(dst);",
    )?;
    let mut query = db.prepare(
        "SELECT p.id,count(e.src) AS incoming FROM unused_pool p
         CROSS JOIN symbols_rows s ON s.id=p.id CROSS JOIN files_rows f ON f.id=s.file_id
         LEFT JOIN unused_edges e ON e.dst=p.id
         GROUP BY p.id ORDER BY incoming,f.path,s.start_byte,s.id LIMIT ?1",
    )?;
    let mut rows = query.query([sql_limit(limit)])?;
    let mut reader = SymbolReader::new(db)?;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        if reached(limit, summary) {
            break;
        }
        sink.row(&QueryRow::Overview(Box::new(
            OverviewRow::UnusedCandidate {
                symbol: Box::new(reader.load(row.get(0)?)?),
                incoming: row.get(1)?,
            },
        )))?;
        summary.result_count += 1;
    }
    Ok(())
}

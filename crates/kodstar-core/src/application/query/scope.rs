// Purpose: 한 조회에서 선택한 파일·선언·관계에 적용되는 분석 누락을 판정한다.
// Pattern: Query Sink.
// Usage: query 실행기가 같은 읽기 트랜잭션에서 행을 전달하고 완료 전에 범위를 평가한다.
// Related: crates/kodstar-core/src/application/query/mod.rs, crates/kodstar-core/src/infrastructure/index/statistics.rs.

mod configurations;

use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Coverage, Result},
    query::Query,
    results::{Progress, QueryMetadata, QueryRow, QuerySink, QuerySummary},
};
use crate::infrastructure::index::statistics;
use rusqlite::{Connection, Statement};

pub(super) struct Output<'a> {
    sink: &'a mut dyn QuerySink,
    ids: Option<Statement<'a>>,
    listing: bool,
}

impl<'a> Output<'a> {
    pub(super) fn new(
        db: &'a Connection,
        sink: &'a mut dyn QuerySink,
        query: &Query,
        coverage: &Coverage,
    ) -> Result<Self> {
        let ids = if !matches!(query, Query::Overview | Query::Unused)
            && coverage.limitations().next().is_some()
        {
            // The read transaction rolls back on every exit, including cancellation.
            // Keep deduplication in SQLite so a full export never builds a second
            // in-memory graph. A clean index pays no preparation cost.
            db.execute_batch(
                "CREATE TEMP TABLE q_scope_ids(id INTEGER PRIMARY KEY);
                CREATE TEMP TABLE q_scope_files(id INTEGER PRIMARY KEY,whole INTEGER NOT NULL);",
            )?;
            Some(db.prepare("INSERT OR IGNORE INTO q_scope_ids VALUES(?1)")?)
        } else {
            None
        };
        Ok(Self {
            sink,
            ids,
            listing: matches!(query, Query::Symbols { .. }),
        })
    }

    pub(super) fn file(&self, db: &Connection, file: i64) -> Result<()> {
        if self.ids.is_some() {
            db.prepare_cached("INSERT OR IGNORE INTO q_scope_files VALUES(?1,1)")?
                .execute([file])?;
        }
        Ok(())
    }

    // Include even isolated seeds, but not the BFS frontier. Only the
    // final route contributes intermediate vertices to a path answer.
    pub(super) fn seeds(&self, db: &Connection) -> Result<()> {
        if self.ids.is_some() {
            db.execute_batch("INSERT OR IGNORE INTO q_scope_ids SELECT id FROM q_seeds;")?;
        }
        Ok(())
    }

    pub(super) fn symbol(&mut self, id: i64) -> Result<()> {
        if let Some(ids) = &mut self.ids {
            ids.execute([id])?;
        }
        Ok(())
    }

    pub(super) fn assess(
        &self,
        db: &Connection,
        query: &Query,
        project: &Coverage,
        cancel: &Cancellation,
        summary: &mut QuerySummary,
    ) -> Result<()> {
        // Overview and an unsuccessful project-wide search cannot establish
        // absence within a smaller selected set.
        if matches!(query, Query::Overview | Query::Unused)
            || summary.result_count == 0
                && matches!(query, Query::Search { .. } | Query::RankedSearch { .. })
        {
            summary.include_coverage(project);
            return Ok(());
        }
        if self.ids.is_none() {
            return Ok(());
        }
        cancel.check()?;
        db.execute_batch("
            INSERT OR IGNORE INTO q_scope_ids
              SELECT a.canonical_id FROM q_scope_ids q CROSS JOIN symbol_aliases a ON a.symbol_id=q.id;
            INSERT OR IGNORE INTO q_scope_ids
              SELECT a.symbol_id FROM q_scope_ids q CROSS JOIN symbol_aliases a ON a.canonical_id=q.id;
            INSERT OR IGNORE INTO q_scope_files
              SELECT s.file_id,0 FROM q_scope_ids q CROSS JOIN symbols_rows s ON s.id=q.id;")?;
        if project.configuration_incomplete_files != 0 {
            configurations::include(db, cancel)?;
        }
        let relevant = statistics::scoped(db)?;
        summary.include_coverage(&relevant);
        cancel.check()
    }
}

impl QuerySink for Output<'_> {
    fn begin(&mut self, metadata: &QueryMetadata) -> Result<()> {
        self.sink.begin(metadata)
    }
    fn row(&mut self, row: &QueryRow) -> Result<()> {
        match row {
            // The file itself already covers every local declaration.
            QueryRow::Symbol(s) if !self.listing || !s.definitions.is_empty() => {
                self.symbol(s.id)?
            }
            QueryRow::Relationship(r) => {
                self.symbol(r.source.id)?;
                if let Some(t) = &r.target {
                    self.symbol(t.id)?;
                }
            }
            _ => {}
        }
        self.sink.row(row)
    }
    fn progress(&mut self, event: &Progress) -> Result<()> {
        self.sink.progress(event)
    }
    fn finish(&mut self, summary: &QuerySummary) -> Result<()> {
        self.sink.finish(summary)
    }
}

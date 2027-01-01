// Purpose: 심볼·파일·경로별 시작점을 정하고 같은 읽기 세대에서 관계를 조회한다.
// Pattern: Query Coordinator.
// Usage: query가 메타데이터를 읽은 뒤 준비한 파일과 출력 예산을 전달한다.
// Related: crates/kodstar-core/src/application/query/selection.rs, crates/kodstar-core/src/application/query/traversal.rs, crates/kodstar-core/src/application/query/relationships.rs.

use super::{documentation, relationships, selection, traversal};
use crate::application::workspace::SelectedProject;
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
    query::{Query, QueryOptions, Selector},
    relations::Direction,
    results::{QueryRow, QuerySink, QuerySummary},
};
use crate::infrastructure::index::reader::SymbolReader;
use rusqlite::Connection;

pub(super) struct Graph<'a, 'out> {
    pub connection: &'a Connection,
    pub selected: &'a SelectedProject,
    pub options: &'a QueryOptions,
    pub cancel: &'a Cancellation,
    pub sink: &'a mut super::scope::Output<'out>,
    pub summary: &'a mut QuerySummary,
    pub limit: Option<usize>,
}

impl Graph<'_, '_> {
    pub(super) fn run(
        &mut self,
        query: &Query,
        first: Option<Result<i64>>,
        second: Option<Result<i64>>,
        symbols: u64,
    ) -> Result<()> {
        let db = self.connection;
        let file = selection::prepared_file(first)?;
        if let Query::Flow { selector } = query {
            let id = selection::select(
                db,
                file,
                selector,
                self.limit,
                self.cancel,
                self.sink,
                self.summary,
            )?;
            self.sink.symbol(id)?;
            return self.flow(id);
        }
        let explain = matches!(query, Query::Explain { .. });
        traversal::setup(db, self.options, explain)?;
        let settings = &self.selected.settings;
        let limits = traversal::Limits {
            maximum: self.options.max_nodes.resolve(settings.max_nodes),
            memory_bytes: (settings.memory_budget / 64).min(512 * 1024),
        };
        let depth = self.options.depth_for(query);
        let direction = self.options.direction_for(query);
        match query {
            Query::Impact {
                file: path,
                name,
                at,
            } => {
                if let Some(name) = name {
                    let selector = Selector {
                        file: path.clone(),
                        name: name.clone(),
                        at: *at,
                    };
                    self.seed(file, &selector, true)?;
                } else {
                    self.sink.file(db, file)?;
                    db.execute(
                        "INSERT INTO q_seeds SELECT id FROM symbols WHERE file_id=?1",
                        [file],
                    )?;
                }
                traversal::impact::run(
                    db,
                    depth,
                    limits,
                    symbols,
                    self.limit,
                    self.cancel,
                    self.summary,
                )?;
            }
            Query::Path { from, to } => {
                let from = self.seed(file, from, false)?;
                let to = selection::select(
                    db,
                    selection::prepared_file(second)?,
                    to,
                    self.limit,
                    self.cancel,
                    self.sink,
                    self.summary,
                )?;
                if from == to {
                    return self.emit_symbol(from);
                }
                // Labels cover a superset of strict and filtered internal walks.
                // Candidates and externals can add paths absent from this index.
                let indexed = self.options.evidence != crate::Evidence::All
                    && !self.options.include_external
                    && matches!(self.options.max_nodes, crate::Limit::Default);
                let possible = if indexed {
                    crate::infrastructure::index::routes::possible(db, from, to, direction)?
                } else {
                    Some(direction)
                };
                if indexed
                    && depth.is_none()
                    && let Some(orientation) = possible
                    && let Some(count) = traversal::shortcut::try_path(
                        db,
                        from,
                        to,
                        orientation,
                        limits
                            .memory_bytes
                            .min(limits.maximum.unwrap_or(usize::MAX).saturating_mul(128)),
                        self.cancel,
                    )?
                {
                    self.summary.visited_count = count as u64;
                } else if possible.is_some() {
                    traversal::traverse(
                        db,
                        direction,
                        depth,
                        limits,
                        self.cancel,
                        self.summary,
                        Some(to),
                    )?;
                    traversal::restrict_to_path(db, to, direction)?;
                }
                // Both endpoints belong to the answer even when disconnected.
                self.sink.symbol(to)?;
            }
            Query::Explain { selector } => {
                let id = self.seed(file, selector, self.options.members)?;
                self.emit_symbol(id)?;
                if self.options.direction != Some(Direction::In) {
                    db.execute("INSERT OR IGNORE INTO q_edges SELECT r.id,'out',1 FROM q_allowed r WHERE r.source_id IN (SELECT id FROM q_seeds)",[])?;
                }
                if self.options.direction != Some(Direction::Out) {
                    db.execute("INSERT OR IGNORE INTO q_edges SELECT r.id,'in',1 FROM q_allowed r WHERE r.target_id IN (SELECT id FROM q_seeds)",[])?;
                }
            }
            Query::Related { selector } | Query::Deps { selector } | Query::Refs { selector } => {
                self.seed(file, selector, self.options.members)?;
                traversal::traverse(
                    db,
                    direction,
                    depth,
                    limits,
                    self.cancel,
                    self.summary,
                    None,
                )?;
            }
            _ => return Err(Error::operation("expected a graph query")),
        }
        self.sink.seeds(db)?;
        relationships::stream_relationships(
            db,
            self.options.sites || explain,
            matches!(query, Query::Impact { .. }),
            self.limit,
            self.cancel,
            self.sink,
            self.summary,
        )?;
        if explain {
            documentation::emit(
                db,
                self.selected,
                self.limit,
                self.cancel,
                self.sink,
                self.summary,
            )?;
        }
        Ok(())
    }

    fn seed(&mut self, file: i64, selector: &Selector, members: bool) -> Result<i64> {
        let id = selection::select(
            self.connection,
            file,
            selector,
            self.limit,
            self.cancel,
            self.sink,
            self.summary,
        )?;
        self.connection
            .execute("INSERT INTO q_seeds VALUES(?1)", [id])?;
        if members {
            traversal::members(self.connection)?;
        }
        Ok(id)
    }

    fn emit_symbol(&mut self, id: i64) -> Result<()> {
        let symbol = SymbolReader::new(self.connection)?.load(id)?;
        self.sink.row(&QueryRow::Symbol(symbol))?;
        self.summary.result_count += 1;
        Ok(())
    }
}

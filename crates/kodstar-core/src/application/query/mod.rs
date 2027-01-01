// Purpose: 조회 종류·metadata·결과 한도와 완료 조정.
// Pattern: Coordinator.
// Usage: Engine이 읽기 snapshot과 sink를 전달.
// Related: crates/kodstar-core/src/application/engine.rs, crates/kodstar-core/src/application/query/selection.rs.

//! Query orchestration on one committed generation.
mod documentation;
mod flow;
mod graph;
pub(crate) mod metadata;
mod overview;
mod relationships;
mod scope;
mod search;
pub(in crate::application) mod selection;
pub(super) mod traversal;
mod unused;

use rusqlite::Connection;

use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::Result;
use crate::domain::query::{Query, QueryOptions};
use crate::domain::results::{MaintenanceReport, QuerySink, QuerySummary};

use crate::application::workspace::SelectedProject;

pub(crate) struct ReadScope<'a> {
    pub selected: &'a SelectedProject,
    pub maintenance: Option<MaintenanceReport>,
}

/// The engine validates options before preparing the project or capturing changes.
pub(super) fn run(
    connection: &Connection,
    scope: ReadScope<'_>,
    query: &Query,
    options: &QueryOptions,
    cancel: &Cancellation,
    sink: &mut dyn QuerySink,
) -> Result<QuerySummary> {
    let span = tracing::info_span!(
        "query",
        rows = tracing::field::Empty,
        visited = tracing::field::Empty
    );
    let _entered = span.enter();
    let selected = scope.selected;
    let (first, second) = selection::requested_files(connection, selected, query);
    // Reading metadata pins the WAL snapshot before publication by another command.
    let mut metadata = metadata::read(connection, selected, options.refresh, scope.maintenance)?;
    let building = selected
        .snapshot
        .as_ref()
        .is_some_and(|s| s.subset.is_some());
    if building {
        metadata.freshness = "building";
        metadata.generation = None;
        metadata.indexed_at = None;
    }
    if matches!(query, Query::Unused | Query::Flow { .. }) {
        crate::infrastructure::index::metadata::require_current_evidence(connection)?;
    }
    let mut output = scope::Output::new(connection, sink, query, &metadata.coverage)?;
    let sink = &mut output;
    sink.begin(&metadata)?;
    let mut summary = QuerySummary {
        complete: true,
        unresolved_count: metadata.unresolved_count,
        ..QuerySummary::default()
    };
    if building {
        summary.complete = false;
        summary.reasons.push("index_building");
    }
    let limit = options.limit.resolve(selected.settings.limit);
    let outcome: Result<()> = (|| {
        match query {
            Query::Symbols { .. } => {
                let file = selection::prepared_file(first)?;
                sink.file(connection, file)?;
                selection::stream_symbols(
                    connection,
                    "s.file_id=?1 AND s.kind<>'file'",
                    &[&file],
                    limit,
                    cancel,
                    sink,
                    &mut summary,
                )?;
            }
            Query::Search { name, prefix } => {
                search::run(connection, name, *prefix, limit, cancel, sink, &mut summary)?
            }
            Query::RankedSearch { text } => {
                search::ranked::run(
                    connection,
                    text,
                    &selected.settings,
                    options,
                    cancel,
                    sink,
                    &mut summary,
                )?;
            }
            Query::Unused => unused::run(
                connection,
                &selected.settings,
                options,
                cancel,
                sink,
                &mut summary,
            )?,
            Query::Overview => {
                overview::run(
                    connection,
                    &selected.settings,
                    options,
                    cancel,
                    sink,
                    &mut summary,
                )?;
            }
            Query::Files { .. } => {
                let file = selection::prepared_file(first)?;
                sink.file(connection, file)?;
                relationships::files(connection, file, options, limit, cancel, sink, &mut summary)?;
            }
            Query::Impact { .. }
            | Query::Path { .. }
            | Query::Related { .. }
            | Query::Deps { .. }
            | Query::Refs { .. }
            | Query::Flow { .. }
            | Query::Explain { .. } => {
                graph::Graph {
                    connection,
                    selected,
                    options,
                    cancel,
                    sink,
                    summary: &mut summary,
                    limit,
                }
                .run(query, first, second, metadata.coverage.symbols)?;
            }
        }
        sink.assess(connection, query, &metadata.coverage, cancel, &mut summary)
    })();
    if let Err(error) = &outcome {
        summary.complete = false;
        summary.reasons.push(
            if error
                .input
                .as_ref()
                .is_some_and(|i| i.code == "source_unavailable")
            {
                "source_unavailable"
            } else {
                match error.kind {
                    crate::domain::diagnostics::ErrorKind::NotFound => "selection_error",
                    crate::domain::diagnostics::ErrorKind::Limit => "resource_limit",
                    _ => "query_error",
                }
            },
        );
    }
    span.record("rows", summary.result_count);
    span.record("visited", summary.visited_count);
    sink.finish(&summary)?;
    outcome?;
    Ok(summary)
}

fn reached(limit: Option<usize>, summary: &mut QuerySummary) -> bool {
    if limit.is_some_and(|limit| summary.result_count >= limit as u64) {
        summary.truncate("result_limit");
        true
    } else {
        false
    }
}

fn sql_limit(limit: Option<usize>) -> i64 {
    limit
        .and_then(|n| n.checked_add(1))
        .and_then(|n| i64::try_from(n).ok())
        .unwrap_or(-1)
}

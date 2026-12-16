// Purpose: 준비한 스냅샷에서 조회·진단·언어 목록을 읽고 결과 전송.
// Pattern: Simple Module.
// Usage: 엔진이 요청에 필요한 동기화를 마친 뒤 호출.
// Related: crates/kodstar-core/src/application/execution/context.rs, crates/kodstar-core/src/application/query/mod.rs, crates/kodstar-core/src/infrastructure/index/mod.rs.

use super::context::{Context, ProjectContext};
use crate::application::query;
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Diagnostic, Error, Result},
    languages::Language,
    query::{Query, QueryOptions},
    results::{QueryMetadata, QueryRow, QuerySink, QuerySummary, Status},
};
use crate::infrastructure::{cache::paths::encoding, index, languages};

pub(super) fn query(
    project: &mut ProjectContext,
    query: &Query,
    options: &QueryOptions,
    cancel: &Cancellation,
    sink: &mut dyn QuerySink,
) -> Result<QuerySummary> {
    if let Query::Changes { since } = query {
        return crate::application::history::impact::run(project, since, options, cancel, sink);
    }
    index::limit_reads(&project.connection, project.selected.settings.memory_budget)?;
    let transaction = project
        .connection
        .is_autocommit()
        .then(|| project.connection.unchecked_transaction())
        .transpose()?;
    let snapshot = &project.connection;
    if matches!(query, Query::Explain { .. }) && project.selected.snapshot.is_none() {
        let checkpoint = index::metadata::checkpoint(snapshot)?;
        let id = crate::infrastructure::history::checkpoints::resolve(
            &project.repository.connection,
            checkpoint
                .as_deref()
                .ok_or_else(|| Error::operation("analysis has no checkpoint"))?,
        )?;
        project.selected.snapshot = Some(project.repository.snapshot(id));
    }
    let result = query::run(
        snapshot,
        query::ReadScope {
            files: project.files.take(),
            selected: &project.selected,
            maintenance: project.maintenance.clone(),
            repository: Some(&mut project.repository),
        },
        query,
        options,
        cancel,
        sink,
    );
    let _cleanup = index::BusyScope::cleanup();
    if let Some(tx) = transaction {
        tx.finish()?;
    } else {
        snapshot.execute_batch("ROLLBACK")?;
    }
    result
}

pub(super) fn status(
    project: &mut ProjectContext,
    doctor: bool,
    cancel: &Cancellation,
    sink: &mut dyn QuerySink,
) -> Result<QuerySummary> {
    index::limit_reads(&project.connection, project.selected.settings.memory_budget)?;
    let transaction = project
        .connection
        .is_autocommit()
        .then(|| project.connection.unchecked_transaction())
        .transpose()?;
    let snapshot = &project.connection;
    let status = index::metadata::status(snapshot)?;
    let indexed_at = status.indexed_at()?;
    let relation_registry_version = status.registry()?;
    let index::metadata::Status {
        generation,
        last_update,
        last_error,
        ..
    } = status;
    let coverage = index::statistics::read(snapshot)?;
    let integrity = if doctor {
        project.repository.verify(cancel)?;
        let check: String = snapshot.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
        if check != "ok" {
            return Err(Error::operation(format!(
                "index integrity check failed: {check}"
            )));
        }
        let mut keys = snapshot.prepare("PRAGMA foreign_key_check")?;
        if keys.query([])?.next()?.is_some() {
            return Err(Error::operation("index foreign-key check failed"));
        }
        index::dictionary::verify(snapshot)?;
        index::atoms::verify(snapshot)?;
        index::dependencies::verify(snapshot)?;
        index::relations::verify(snapshot)?;
        Some(check)
    } else {
        None
    };
    project.repository.release();
    sink.begin(&QueryMetadata {
        history: project.selected.history.clone(),
        maintenance: project.maintenance.clone(),
        schema_version: 2,
        relation_registry_version,
        engine_version: crate::VERSION,
        root: Some(project.selected.root.to_string_lossy().into_owned()),
        root_encoding: encoding(&project.selected.root),
        generation: Some(generation),
        indexed_at: Some(indexed_at),
        freshness: project.refresh.as_str(),
        unresolved_count: coverage.unresolved,
        coverage: coverage.clone(),
    })?;
    let published = generation > 0 && last_error.is_none();
    sink.row(&QueryRow::Status(Status {
        history: project.selected.history.clone(),
        maintenance: project.maintenance.clone(),
        root: project.selected.root.to_string_lossy().into_owned(),
        cache: project.cache.directory.to_string_lossy().into_owned(),
        generation,
        indexed_at,
        last_update,
        last_error,
        coverage: coverage.clone(),
        storage_version: index::STORAGE_VERSION,
        integrity,
    }))?;
    let mut count = 1;
    if doctor {
        let mut statement = snapshot.prepare("SELECT d.code,d.message,f.display_path,d.line FROM diagnostics d LEFT JOIN files f ON f.id=d.file_id ORDER BY f.path,d.id")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            cancel.check()?;
            sink.row(&QueryRow::Diagnostic(Diagnostic {
                code: row.get(0)?,
                message: row.get(1)?,
                file: row.get(2)?,
                line: row.get(3)?,
            }))?;
            count += 1;
        }
    }
    let mut summary = QuerySummary {
        complete: true,
        result_count: count,
        ..QuerySummary::default()
    };
    summary.include_coverage(&coverage);
    if !published {
        summary.complete = false;
        summary.reasons.push("analysis_unpublished");
    }
    sink.finish(&summary)?;
    let _cleanup = index::BusyScope::cleanup();
    if let Some(tx) = transaction {
        tx.finish()?;
    } else {
        snapshot.execute_batch("ROLLBACK")?;
    }
    Ok(summary)
}

pub(super) fn languages(
    context: &Context<'_>,
    cancel: &Cancellation,
    sink: &mut dyn QuerySink,
) -> Result<QuerySummary> {
    sink.begin(&context.metadata(cancel)?)?;
    let mut count = 0;
    for language in Language::ALL.into_iter().map(languages::capability) {
        sink.row(&QueryRow::Language(language))?;
        count += 1;
    }
    let summary = QuerySummary {
        complete: true,
        result_count: count,
        ..QuerySummary::default()
    };
    sink.finish(&summary)?;
    Ok(summary)
}

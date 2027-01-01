// Purpose: 변경 신호의 debounce·재스캔·갱신과 watch 취소 정책.
// Pattern: Coordinator.
// Usage: Command::Watch 실행 시 엔진이 프로젝트·취소·결과 sink를 전달.
// Related: crates/kodstar-core/src/infrastructure/watch.rs, crates/kodstar-core/src/application/execution/context.rs.

use super::context::Context;
use crate::application::workspace::{self, ProjectOptions, SelectedProject};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Diagnostic, ErrorKind, Result},
    results::{QueryRow, QuerySink, QuerySummary},
};
use crate::infrastructure::{cache::CacheStore, index, watch::Changes};
use std::time::{Duration, Instant};

pub(super) struct Watch {
    changes: Changes,
    options: ProjectOptions,
    initial: bool,
}

impl Watch {
    pub(super) fn start(
        options: &ProjectOptions,
        project: &SelectedProject,
        store: &CacheStore,
    ) -> Result<Self> {
        Ok(Self {
            changes: Changes::start(&project.root, &store.home, &project.settings.exclude)?,
            options: options.clone(),
            initial: true,
        })
    }

    // Re-read all layers under the writer lease. A malformed update must
    // never publish a generation using stale exclusion or language rules.
    pub(super) fn reload(
        &mut self,
        engine: &crate::Engine,
        project: &mut SelectedProject,
        connection: &rusqlite::Connection,
        cancel: &Cancellation,
    ) -> Result<()> {
        if std::mem::take(&mut self.initial) {
            return Ok(());
        }
        let store = &engine.cache;
        let (settings, auto_jobs) = workspace::load_settings(
            engine,
            &self.options,
            &project.root,
            &project.cwd,
            true,
            cancel,
        )?;
        let replacement = (settings.exclude != project.settings.exclude)
            .then(|| Changes::start(&project.root, &store.home, &settings.exclude))
            .transpose()?;
        if settings.db_cache_bytes != project.settings.db_cache_bytes {
            index::set_cache_budget(connection, true, settings.db_cache_bytes)?;
        }
        if let Some(changes) = replacement {
            self.changes = changes;
        }
        project.settings = settings;
        project.auto_jobs = auto_jobs;
        Ok(())
    }
}

fn changes<'a>(context: &'a Context<'_>) -> Result<&'a Changes> {
    context
        .project
        .as_ref()
        .and_then(|p| p.watch.as_ref())
        .map(|w| &w.changes)
        .ok_or_else(|| crate::domain::diagnostics::Error::operation("watch observer is missing"))
}

pub(crate) fn run(
    context: &mut Context<'_>,
    cancel: &Cancellation,
    sink: &mut dyn QuerySink,
) -> Result<QuerySummary> {
    let project = context.required()?;
    let initial = project.report.take().ok_or_else(|| {
        crate::domain::diagnostics::Error::operation("watch initial synchronization is missing")
    })?;
    sink.begin(&initial.metadata(crate::domain::query::Refresh::Metadata))?;
    let mut summary = QuerySummary {
        complete: true,
        result_count: 1,
        unresolved_count: initial.coverage.unresolved,
        ..QuerySummary::default()
    };
    summary.include_coverage(&initial.coverage);
    sink.row(&QueryRow::Init(initial))?;
    let period = Duration::from_secs(if changes(context)?.polling_only() {
        1
    } else {
        30
    });
    let mut last_scan = Instant::now();
    let mut last_event = None;
    let mut updating = false;
    let outcome: Result<()> = (|| {
        loop {
            cancel.check()?;
            if changes(context)?.take_changes() {
                last_event = Some(Instant::now());
            }
            if let Some(message) = changes(context)?.take_error()? {
                sink.row(&QueryRow::Diagnostic(Diagnostic {
                    code: "watch_rescan".into(),
                    message,
                    file: None,
                    line: None,
                }))?;
                summary.result_count += 1;
            }
            if last_scan.elapsed() >= period
                || last_event
                    .is_some_and(|instant: Instant| instant.elapsed() >= Duration::from_millis(200))
            {
                updating = true;
                let cancel = &cancel.request();
                let _wait = crate::infrastructure::index::runtime::BusyScope::enter(cancel);
                cancel.set_lock_timeout(context.required()?.selected.settings.lock_timeout_ms);
                let outcome = context
                    .synchronize(cancel, &mut |event| sink.progress(event))
                    .and_then(|()| {
                        context.required()?.report.take().ok_or_else(|| {
                            crate::domain::diagnostics::Error::operation(
                                "watch synchronization report is missing",
                            )
                        })
                    });
                match outcome {
                    Ok(report) => {
                        summary.include_coverage(&report.coverage);
                        summary.unresolved_count = report.coverage.unresolved;
                        if report.changed {
                            sink.row(&QueryRow::Init(report))?;
                            summary.result_count += 1;
                        }
                    }
                    Err(error) if error.kind == ErrorKind::Cancelled => return Err(error),
                    Err(error) => {
                        if !summary.reasons.contains(&"watch_update_failed") {
                            summary.reasons.push("watch_update_failed");
                        }
                        sink.row(&QueryRow::Diagnostic(Diagnostic {
                            code: "watch_update_failed".into(),
                            message: error.to_string(),
                            file: None,
                            line: None,
                        }))?;
                        summary.result_count += 1;
                    }
                }
                updating = false;
                last_event = None;
                last_scan = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    })();
    // A bounded MCP watch treats idle expiry as normal. Preserve outstanding work.
    if updating || last_event.is_some() || changes(context)?.take_changes() {
        summary.reasons.push("watch_update_pending");
    }
    summary.complete = false;
    summary.reasons.push(
        if outcome
            .as_ref()
            .is_err_and(|error| error.kind == ErrorKind::Cancelled)
        {
            "cancelled"
        } else {
            "watch_failed"
        },
    );
    sink.finish(&summary)?;
    outcome?;
    Ok(summary)
}

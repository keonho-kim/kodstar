// Purpose: cache 목록·명시적 정리·TTL·용량 정책의 실행.
// Pattern: Coordinator.
// Usage: Command::Cache와 자동 maintenance가 같은 정책을 호출.
// Related: crates/kodstar-core/src/application/maintenance.rs, crates/kodstar-core/src/infrastructure/cache/catalog.rs, crates/kodstar-core/src/infrastructure/cache/removal.rs.

use super::workspace::{self, ProjectOptions, SelectedProject, Selection, settings::Settings};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
    results::{QueryMetadata, QueryRow, QuerySink, QuerySummary},
};
use crate::infrastructure::cache::{
    CacheStore,
    catalog::{Catalog, Record},
    now_seconds,
    removal::{self, Removal},
};
use std::path::Path;

#[derive(Clone, Copy, Debug)]
pub enum CacheRequest {
    List,
    ListProject,
    Clean { all: bool },
    Gc { dry_run: bool },
}

pub(super) struct Policy<'a> {
    pub settings: &'a Settings,
    pub request: CacheRequest,
    pub protected: Option<&'a Path>,
    pub now: u64,
    pub deadline: Option<std::time::Instant>,
}

pub(crate) fn run(
    engine: &crate::Engine,
    project: &ProjectOptions,
    request: CacheRequest,
    cancel: &Cancellation,
    sink: &mut dyn QuerySink,
    prepared: Option<&SelectedProject>,
    metadata: QueryMetadata,
) -> Result<QuerySummary> {
    let store = &engine.cache;
    let selected;
    let loaded;
    let (settings, mut catalog) = if matches!(
        request,
        CacheRequest::ListProject | CacheRequest::Clean { all: false }
    ) {
        // A project-scoped MCP request must not even inspect another
        // project's directory or take the shared catalog's SQLite lock.
        selected = workspace::select(engine, project, Selection::Cache, cancel)?;
        let catalog = Catalog::project(store, &selected.root, &selected.identity, cancel)?;
        (&selected.settings, catalog)
    } else {
        let settings = if let Some(selected) = prepared {
            &selected.settings
        } else {
            let explicit = project.config.as_ref().map(|path| project.cwd.join(path));
            (loaded, _) = engine.configurations.load(
                &store.home,
                None,
                explicit.as_deref(),
                &project.overrides,
            )?;
            &loaded
        };
        let current = prepared.map(|s| (s.root.as_path(), s.identity.as_str()));
        (settings, Catalog::scan(store, current, cancel, None)?)
    };
    let mut summary = QuerySummary {
        complete: true,
        ..QuerySummary::default()
    };
    sink.begin(&metadata)?;
    let outcome = collect(
        store,
        &mut catalog,
        Policy {
            settings,
            request,
            protected: None,
            deadline: None,
            now: now_seconds()?,
        },
        cancel,
        &mut summary,
        |record, action| sink.row(&QueryRow::Cache(record.entry(action))),
    );
    if outcome.is_err() {
        summary.complete = false;
        summary.reasons.push("cache_operation_failed");
    }
    sink.finish(&summary)?;
    outcome?;
    Ok(summary)
}

pub(super) fn collect(
    store: &CacheStore,
    catalog: &mut Catalog,
    policy: Policy<'_>,
    cancel: &Cancellation,
    summary: &mut QuerySummary,
    mut emit: impl FnMut(&Record, &'static str) -> Result<()>,
) -> Result<u64> {
    let ttl = policy
        .settings
        .cache_ttl_days
        .checked_mul(86400)
        .ok_or_else(|| Error::argument("cache_ttl_days overflows seconds"))?;
    let mut total = catalog.total_bytes;
    let complete = catalog.size_complete;
    catalog.visit(|mut record| {
        let mut action = "keep";
        cancel.check()?;
        summary.visited_count += 1;
        let reason = match policy.request {
            CacheRequest::List | CacheRequest::ListProject => None,
            CacheRequest::Clean { .. } => Some("explicit_cleanup"),
            CacheRequest::Gc { .. } if policy.now.saturating_sub(record.last_used) >= ttl => {
                Some("expired")
            }
            CacheRequest::Gc { .. } if complete && total > policy.settings.cache_budget_bytes => {
                Some("capacity")
            }
            _ => None,
        };
        if let Some(reason) = reason {
            if policy.protected == Some(record.root.as_path()) {
                record.state.reason = Some("current_project");
            } else if record.active {
                record.state.reason = Some("active");
            } else if !record.state.safe {
                summary.complete = false;
                if !summary.reasons.contains(&"protected_cache") {
                    summary.reasons.push("protected_cache");
                }
            } else if policy
                .deadline
                .is_some_and(|deadline| std::time::Instant::now() >= deadline)
            {
                record.state.reason = Some("maintenance_time_limit");
                summary.complete = false;
                if !summary.reasons.contains(&"maintenance_time_limit") {
                    summary.reasons.push("maintenance_time_limit");
                }
            } else if matches!(policy.request, CacheRequest::Gc { dry_run: true }) {
                action = "would_remove";
                record.state.reason = Some(reason);
                total = total.saturating_sub(record.state.bytes);
            } else {
                let stamp =
                    matches!(policy.request, CacheRequest::Gc { .. }).then_some(record.last_used);
                let outcome = removal::remove(store, &record, stamp, cancel)?;
                match outcome {
                    Removal::Removed => {
                        action = "removed";
                        record.state.reason = Some(reason);
                        total = total.saturating_sub(record.state.bytes);
                    }
                    Removal::Protected(reason) => {
                        record.active = reason == "active";
                        record.state.reason = Some(reason);
                        if matches!(reason, "project_changed" | "unknown_data") {
                            summary.complete = false;
                            if !summary.reasons.contains(&"protected_cache") {
                                summary.reasons.push("protected_cache");
                            }
                        }
                    }
                }
            }
        }
        emit(&record, action)?;
        summary.result_count += 1;
        Ok(())
    })?;
    if matches!(policy.request, CacheRequest::Gc { .. }) {
        if total > policy.settings.cache_budget_bytes {
            summary.complete = false;
            summary.reasons.push("cache_budget_unmet");
        }
        if !catalog.size_complete {
            summary.complete = false;
            summary.reasons.push("cache_size_incomplete");
        }
    }
    if let Some(reason) = catalog.stop_reason {
        summary.complete = false;
        if !summary.reasons.contains(&reason) {
            summary.reasons.push(reason);
        }
    }
    Ok(total)
}

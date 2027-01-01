// Purpose: 일반 분석·조회에서 제한된 자동 GC의 빈도와 현재 루트 보호.
// Pattern: Coordinator.
// Usage: 분석 실행과 no-refresh 조회가 실제 작업 시작 전에 호출.
// Related: crates/kodstar-core/src/application/cache.rs, crates/kodstar-core/src/infrastructure/cache/maintenance.rs.

use super::{
    cache::{self, CacheRequest, Policy},
    workspace::SelectedProject,
};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, ErrorKind, Result},
    results::{MaintenanceReport, QuerySummary},
};
use crate::infrastructure::cache::{
    CacheStore,
    catalog::Catalog,
    inspection::ScanBudget,
    maintenance::{self, SavedState, StateLease},
};

pub(crate) fn run(
    store: &CacheStore,
    selected: &SelectedProject,
    now: u64,
    cancel: &Cancellation,
) -> Result<Option<MaintenanceReport>> {
    cancel.check()?;
    // A project-bound MCP request must not schedule cleanup of other roots.
    if store.bound.is_some() {
        return Ok(None);
    }
    match automatic(store, selected, now, cancel) {
        Ok(report) => Ok(report),
        Err(error) if error.kind == ErrorKind::Cancelled => Err(error),
        Err(error) => {
            cancel.check()?;
            tracing::warn!(%error, "automatic cache maintenance unavailable");
            Ok(Some(unavailable(now, "maintenance_unavailable")))
        }
    }
}

fn unavailable(now: u64, reason: &str) -> MaintenanceReport {
    MaintenanceReport {
        last_run_at: now,
        status: "partial".into(),
        complete: false,
        visited: 0,
        removed: 0,
        remaining_bytes: 0,
        size_complete: false,
        reason: Some(reason.into()),
    }
}

pub(super) fn record_registration_failure(report: &mut Option<MaintenanceReport>, at: u64) {
    let reason = "maintenance_catalog_unavailable";
    let Some(existing) = report else {
        *report = Some(unavailable(at, reason));
        return;
    };
    existing.complete = false;
    existing.size_complete = false;
    if existing.status == "complete" {
        existing.status = "partial".into();
    }
    match &mut existing.reason {
        Some(reasons) if !reasons.contains(reason) => {
            reasons.push(',');
            reasons.push_str(reason);
        }
        None => existing.reason = Some(reason.into()),
        _ => {}
    }
}

fn automatic(
    store: &CacheStore,
    selected: &SelectedProject,
    now: u64,
    cancel: &Cancellation,
) -> Result<Option<MaintenanceReport>> {
    // The JSON tuple is at most 64 bytes for three u64 values. Preserve the
    // existing fingerprint without heap allocations on the non-expired path.
    let mut buffer = [0; 64];
    let mut policy = std::io::Cursor::new(buffer.as_mut_slice());
    serde_json::to_writer(
        &mut policy,
        &(
            selected.settings.cache_ttl_days,
            selected.settings.cache_budget_bytes,
            selected.settings.auto_gc_interval_seconds,
        ),
    )
    .map_err(|error| Error::caused_by("encode cache lifetime policy", error))?;
    let len = policy.position() as usize;
    let hash = blake3::hash(&buffer[..len]).to_hex();
    let current = |state: &SavedState| {
        state.policy_hash == hash.as_str()
            && state.report.last_run_at <= now
            && now - state.report.last_run_at < selected.settings.auto_gc_interval_seconds
    };
    // A completed, atomically published report needs no exclusive lock.
    // On expiry recheck after acquiring it, as another session may have run GC.
    if let Some(state) = maintenance::read(&store.home)?
        && state.report.status != "running"
        && current(&state)
    {
        return Ok(Some(state.report));
    }
    let Some(lease) = StateLease::acquire(store, cancel)? else {
        return Ok(None);
    };
    let mut resume = None;
    if let Some(mut state) = maintenance::read(&store.home)? {
        if state.policy_hash == hash.as_str() {
            resume = state.resume_after;
        }
        if state.report.status == "running" {
            state.report.status = "interrupted".into();
            state.report.complete = false;
            state.report.reason = Some("previous automatic GC did not publish completion".into());
            lease.write(&state)?;
        }
        if current(&state) {
            return Ok(Some(state.report));
        }
    }
    let mut state = SavedState::new(
        hash.to_string(),
        MaintenanceReport {
            last_run_at: now,
            status: "running".into(),
            complete: false,
            visited: 0,
            removed: 0,
            remaining_bytes: 0,
            size_complete: false,
            reason: None,
        },
    );
    state.resume_after = resume;
    let mut summary = QuerySummary {
        complete: true,
        ..Default::default()
    };
    let outcome: Result<()> = (|| {
        let mut budget = ScanBudget::new(resume);
        let mut catalog = Catalog::scan(store, None, cancel, Some(&mut budget))?;
        // Only a nonempty catalog can cause partial deletion. Always record the outcome.
        if catalog.count != 0 {
            lease.write(&state)?;
        }
        let remaining = cache::collect(
            store,
            &mut catalog,
            Policy {
                settings: &selected.settings,
                request: CacheRequest::Gc { dry_run: false },
                protected: Some(&selected.root),
                now,
                deadline: Some(budget.deadline()),
            },
            cancel,
            &mut summary,
            |_, action| {
                if action == "removed" {
                    state.report.removed += 1;
                }
                Ok(())
            },
        )?;
        state.resume_after = budget.resume_after;
        state.report.complete = summary.complete;
        state.report.status = if summary.complete {
            "complete"
        } else {
            "partial"
        }
        .into();
        state.report.remaining_bytes = remaining;
        state.report.size_complete = catalog.size_complete;
        state.report.reason = (!summary.reasons.is_empty()).then(|| summary.reasons.join(","));
        Ok(())
    })();
    state.report.visited = summary.visited_count;
    if let Err(error) = &outcome {
        state.report.status = if error.kind == ErrorKind::Cancelled {
            "cancelled"
        } else {
            "failed"
        }
        .into();
        state.report.reason = Some(
            if error.kind == ErrorKind::Cancelled {
                "maintenance_cancelled"
            } else {
                "maintenance_unavailable"
            }
            .into(),
        );
    }
    if let Err(error) = lease.write(&state) {
        tracing::warn!(%error, "unable to publish cache maintenance outcome");
        state.report.complete = false;
        state.report.status = "partial".into();
        state.report.reason = Some("maintenance_report_unavailable".into());
    }
    if let Err(error) = outcome {
        if error.kind == ErrorKind::Cancelled {
            return Err(error);
        }
        tracing::warn!(%error,"automatic cache maintenance failed");
    }
    cancel.check()?;
    Ok(Some(state.report))
}

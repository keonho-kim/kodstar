// Purpose: 단일 native worker의 문맥과 분석 stack 예약 소유.
// Pattern: Resource Scope.
// Usage: pipeline이 worker 역할에 맞춰 stack과 native 문맥을 배정.
// Related: crates/kodstar-core/src/application/analysis/budget.rs, crates/kodstar-core/src/application/analysis/workers.rs.

use crate::{
    application::workspace::SelectedProject, domain::diagnostics::Result, infrastructure::clang,
};
use std::sync::Arc;

pub(in crate::application) const WORKER_STACK_BYTES: usize = 16 * 1024 * 1024;
pub(in crate::application) const GENERAL_STACK_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone)]
pub(super) struct Resources {
    pub native: Option<clang::Configuration>,
    pub bytes: usize,
}

impl Resources {
    pub fn new(project: &SelectedProject) -> Result<Self> {
        let bytes = project.settings.native_phase_bytes()?;
        Ok(Self {
            native: project
                .snapshot
                .clone()
                .map(|snapshot| clang::Configuration {
                    snapshot,
                    root: project.root.clone(),
                    max_file: project.settings.max_file_bytes,
                    budget: bytes,
                    headers: Arc::new(kodstar_clang::HeaderDecoder::default()),
                    excludes: project.settings.exclude.clone(),
                }),
            bytes,
        })
    }
}

// The writer needs its own CPU. With the default budgets the initial load
// becomes write-bound by four parsers. Keep the configured allocation if
// reserving more input buffers and stacks would exceed the memory budget.
pub(super) fn parallel(project: &SelectedProject) -> SelectedProject {
    let mut adjusted = project.clone();
    let slots = std::thread::available_parallelism().map_or(1, usize::from);
    let jobs = slots.saturating_sub(1).min(4).max(project.settings.jobs);
    adjusted.settings.jobs = jobs;
    if adjusted.settings.native_phase_bytes().is_err() {
        adjusted.settings.jobs = project.settings.jobs;
    }
    adjusted
}

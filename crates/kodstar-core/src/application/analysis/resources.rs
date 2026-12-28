// Purpose: 분석 단계의 공유 문맥, 파싱 작업자 수와 스택 예산을 결정한다.
// Pattern: Resource Scope.
// Usage: pipeline이 worker 역할에 맞춰 스택과 동시성 한도를 배정.
// Related: crates/kodstar-core/src/application/analysis/budget.rs, crates/kodstar-core/src/application/analysis/workers.rs.

use crate::{application::workspace::SelectedProject, domain::diagnostics::Result};
use std::sync::Arc;
mod load;

pub(in crate::application) const GENERAL_STACK_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone)]
pub(super) struct Resources {
    pub load: Option<Arc<load::Control>>,
}

impl Resources {
    pub fn new(project: &SelectedProject) -> Result<Self> {
        project.settings.validate_stacks()?;
        Ok(Self {
            load: (project.auto_jobs && project.settings.jobs > 2)
                .then(|| Arc::new(load::Control::new(project.settings.jobs))),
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
    while adjusted.settings.jobs > project.settings.jobs
        && adjusted.settings.validate_stacks().is_err()
    {
        adjusted.settings.jobs -= 1;
    }
    adjusted
}

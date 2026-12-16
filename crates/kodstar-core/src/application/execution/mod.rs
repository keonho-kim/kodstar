// Purpose: 요청별 취소·SQLite 대기 범위와 프로젝트 준비·동기화 순서.
// Pattern: Resource Scope.
// Usage: 엔진 명령이 검증과 실행을 마칠 때까지 요청을 소유.
// Related: crates/kodstar-core/src/application/execution/context.rs, crates/kodstar-core/src/application/execution/commands.rs.

mod cached;
pub(crate) mod commands;
pub(crate) mod context;
mod prepare;
mod reads;
pub(super) mod refresh;
mod state;
mod watch;

use super::{engine::Engine, workspace::ProjectOptions};
use crate::domain::{cancellation::Cancellation, diagnostics::Result, results::Progress};
use crate::infrastructure::{cache::CacheStore, index::BusyScope};
use context::{Context, Plan};

struct Request<'a> {
    store: &'a CacheStore,
    project: &'a ProjectOptions,
    cancel: Cancellation,
    _wait: BusyScope,
    _span: tracing::span::EnteredSpan,
}

impl<'a> Request<'a> {
    fn start(
        engine: &'a Engine,
        project: &'a ProjectOptions,
        cancel: &Cancellation,
        handler: &'static str,
    ) -> Result<Self> {
        let mut cancel = cancel.request();
        if let Some((_, identity)) = &engine.cache.bound {
            cancel.bind(identity.clone());
        }
        cancel.check()?;
        Ok(Self {
            store: &engine.cache,
            project,
            _wait: BusyScope::enter(&cancel),
            _span: tracing::info_span!("command", handler).entered(),
            cancel,
        })
    }

    fn prepare(
        &self,
        plan: Plan<'_>,
        progress: &mut dyn FnMut(&Progress) -> Result<()>,
    ) -> Result<Context<'_>> {
        let mut context = {
            let _prepare = tracing::info_span!("prepare").entered();
            Context::prepare(self.store, self.project, plan, &self.cancel)?
        };
        {
            let _sync = tracing::info_span!("synchronize").entered();
            context.synchronize(&self.cancel, progress)?;
        }
        progress(&Progress::phase("execute"))?;
        Ok(context)
    }
}

// Purpose: 명령의 프로젝트·lease·connection·초기 및 반복 동기화 수명.
// Pattern: Command Context.
// Usage: 명령 실행기가 준비하고 조회와 watch가 사용한다.
// Related: crates/kodstar-core/src/application/execution/mod.rs, crates/kodstar-core/src/application/analysis/mod.rs, crates/kodstar-core/src/application/workspace/mod.rs.

use super::super::{
    analysis::{self, InitOptions},
    maintenance,
    query::metadata,
    workspace::{self, ProjectOptions, SelectedProject, Selection},
};
use super::state::{InputState, Intent};
use crate::application::history::capture;
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, ErrorKind, Result},
    query::Refresh,
    results::{InitReport, MaintenanceReport, Progress, QueryMetadata},
};
use crate::infrastructure::{
    cache::{CacheStore, ProjectCache, now_seconds},
    history::Repository,
    index,
};
use rusqlite::Connection;
use std::time::Instant;

#[derive(Clone, Copy)]
pub(in crate::application) enum Plan<'a> {
    Init(&'a InitOptions),
    Project(Refresh),
    Read(Refresh, &'a crate::Query, &'a super::refresh::Refreshes),
    StoredStatus,
    StoredRevision(&'a str, &'a crate::Query),
    Diagnostics(Refresh),
    Revision(&'a str, Refresh),
    Optional(Refresh),
    Watch,
    Detached,
}

pub(crate) struct ProjectContext {
    // Connections and observers close before the project lease is released.
    pub connection: Connection,
    pub database: std::path::PathBuf,
    pub(super) input: InputState,
    pub(super) files: Option<crate::application::query::Files>,
    pub repository: Repository,
    pub cache: ProjectCache,
    pub selected: SelectedProject,
    pub report: Option<InitReport>,
    pub maintenance: Option<MaintenanceReport>,
    pub refresh: Refresh,
}

pub(crate) struct Context<'a> {
    pub store: &'a CacheStore,
    pub project: Option<ProjectContext>,
    pub(super) leader: Option<super::refresh::Leader>,
    intent: Intent,
    started: Instant,
    // The process lease outlives project observers, connections and repository locks.
    _installation: Option<crate::infrastructure::cache::locks::FileLock>,
}

impl<'a> Context<'a> {
    pub(super) fn prepare(
        store: &'a CacheStore,
        options: &ProjectOptions,
        plan: Plan<'_>,
        cancel: &Cancellation,
    ) -> Result<Self> {
        let started = Instant::now();
        let (selection, intent, refresh) = match plan {
            Plan::Init(options) => (
                Selection::Init(options.path.as_deref()),
                Intent::Initialize { full: options.full },
                options.refresh(),
            ),
            Plan::StoredStatus => (Selection::Existing, Intent::Diagnostics, Refresh::None),
            Plan::Diagnostics(refresh) => (Selection::Existing, Intent::Diagnostics, refresh),
            Plan::Read(refresh, ..)
            | Plan::Project(refresh)
            | Plan::Optional(refresh)
            | Plan::Revision(_, refresh) => (Selection::Existing, Intent::Regular, refresh),
            Plan::Watch => (Selection::Existing, Intent::Regular, Refresh::Metadata),
            Plan::StoredRevision(..) | Plan::Detached => {
                (Selection::Existing, Intent::Regular, Refresh::None)
            }
        };
        let mut context = Self {
            _installation: crate::infrastructure::installation::lease(store, false, cancel)?,
            store,
            project: None,
            leader: None,
            intent,
            started,
        };
        if matches!(plan, Plan::Detached) {
            return Ok(context);
        }
        let selected = match workspace::select(store, options, selection, cancel) {
            Ok(selected) => selected,
            Err(error)
                if matches!(plan, Plan::Optional(_))
                    && options.root.is_none()
                    && error.kind == ErrorKind::NotFound =>
            {
                return Ok(context);
            }
            Err(error) => return Err(error),
        };
        if context._installation.is_none()
            && (context.intent.initializes() || Repository::exists(&selected.root))
        {
            context._installation =
                crate::infrastructure::installation::lease(store, true, cancel)?;
        }
        if let Some(project) = super::cached::prepare(&mut context, &selected, plan, cancel)? {
            context.project = Some(project);
            return Ok(context);
        }
        let shared = context
            .leader
            .as_ref()
            .map_or(cancel, |leader| &leader.cancel);
        let _scope = index::BusyScope::enter(shared);
        let prepared = (|| {
            let maintenance = maintenance::run(store, &selected, now_seconds()?, shared)?;
            let mut project =
                if let Plan::Revision(revision, _) | Plan::StoredRevision(revision, _) = plan {
                    super::prepare::revision(store, selected, revision, refresh, shared)?
                } else {
                    super::prepare::project(
                        store,
                        selected,
                        &context.intent,
                        refresh,
                        matches!(plan, Plan::Watch),
                        shared,
                    )?
                };
            project.maintenance = maintenance;
            Ok(project)
        })();
        if let Some(leader) = &context.leader {
            leader.seal();
        }
        if let Err(error) = &prepared
            && let Some(leader) = context.leader.take()
        {
            leader.finish(Err(error), None);
            cancel.check()?;
        }
        context.project = Some(prepared?);
        Ok(context)
    }

    pub(super) fn synchronize(
        &mut self,
        cancel: &Cancellation,
        progress: &mut dyn FnMut(&Progress) -> Result<()>,
    ) -> Result<()> {
        if self
            .project
            .as_ref()
            .is_some_and(|p| !p.connection.is_autocommit())
        {
            return Ok(());
        }
        let leader = self.leader.take();
        let shared = leader.as_ref().map_or(cancel, |leader| &leader.cancel);
        let _scope = index::BusyScope::enter(shared);
        let mut delivery = Ok(());
        let result = self.synchronize_inner(shared, &mut |event| {
            let Some(leader) = &leader else {
                return progress(event);
            };
            if delivery.is_ok() && !cancel.is_cancelled() {
                delivery = progress(event);
                if delivery.is_err() {
                    leader.detach_caller();
                }
            }
            shared.check()
        });
        if let Some(leader) = leader {
            leader.finish(result.as_ref().map(|_| ()), self.project.as_ref());
            delivery?;
            cancel.check()?;
        }
        if let Some(project) = &mut self.project
            && project.input.watching()
        {
            project.repository.release();
        }
        result
    }

    fn synchronize_inner(
        &mut self,
        cancel: &Cancellation,
        progress: &mut dyn FnMut(&Progress) -> Result<()>,
    ) -> Result<()> {
        let Some(project) = &mut self.project else {
            return Ok(());
        };
        progress(&Progress::phase("lock"))?;
        project.repository.acquire(cancel)?;
        if self.intent.initializes() || project.refresh != Refresh::None {
            if !project.input.historical() {
                progress(&Progress::phase("capture"))?;
                let (mut state, id) = capture::run(
                    &mut project.repository,
                    &self.store.home,
                    &project.selected.settings,
                    project.refresh == Refresh::Verify,
                    cancel,
                )?;
                project.selected.snapshot = Some(project.repository.snapshot(id));
                state.analysis_checkpoint = Some(state.checkpoint.clone());
                project.selected.history = Some(state);
            }
            let _writer = project.cache.writer(cancel)?;
            let outcome = analysis::run(
                analysis::Session {
                    selected: &project.selected,
                    cache: &project.cache,
                    database: &project.database,
                    started: self.started,
                    maintenance: project.maintenance.clone(),
                },
                &mut project.connection,
                InitOptions {
                    path: None,
                    full: self.intent.full(),
                    verify: project.refresh == Refresh::Verify,
                },
                cancel,
                progress,
            );
            let report = match outcome {
                Ok(report) => report,
                Err(error) if self.intent.diagnostic() => {
                    if let Some(state) = &mut project.selected.history {
                        state.analysis_error = Some(error.to_string());
                        state.analysis_checkpoint =
                            index::metadata::checkpoint(&project.connection)?;
                    }
                    project.cache.touch()?;
                    return Ok(());
                }
                Err(error) => return Err(error),
            };
            project.maintenance = report.maintenance.clone();
            project.report = Some(report);
        } else {
            let mut state = if project.input.historical() {
                project
                    .selected
                    .history
                    .clone()
                    .ok_or_else(|| Error::operation("historical context has no checkpoint"))?
            } else {
                project.repository.state()?
            };
            let (checkpoint, error) = index::metadata::outcome(&project.connection)?;
            state.analysis_checkpoint = checkpoint;
            state.analysis_error = error;
            project.selected.history = Some(state);
        }
        project.cache.touch()?;
        self.intent.synchronized();
        self.started = Instant::now();
        Ok(())
    }

    pub(super) fn required(&mut self) -> Result<&mut ProjectContext> {
        self.project
            .as_mut()
            .ok_or_else(|| Error::operation("command requires a prepared project"))
    }

    pub(super) fn metadata(&self, cancel: &Cancellation) -> Result<QueryMetadata> {
        let Some(project) = &self.project else {
            return Ok(metadata::detached());
        };
        if let Some(report) = &project.report {
            return Ok(report.metadata(project.refresh));
        }
        cancel.check()?;
        index::limit_reads(&project.connection, project.selected.settings.memory_budget)?;
        let snapshot = project.connection.unchecked_transaction()?;
        let metadata = metadata::read(
            &snapshot,
            &project.selected,
            project.refresh,
            project.maintenance.clone(),
        )?;
        let _cleanup = index::BusyScope::cleanup();
        snapshot.finish()?;
        Ok(metadata)
    }
}

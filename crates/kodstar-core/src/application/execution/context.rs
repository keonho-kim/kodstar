// Purpose: 프로젝트와 인덱스의 사용권, 갱신 잠금, 고정된 읽기 세대의 수명.
// Pattern: Command Context.
// Usage: Request가 명령 전에 준비하고 watch가 같은 연결에서 반복 갱신한다.
// Related: crates/kodstar-core/src/application/execution/mod.rs, crates/kodstar-core/src/application/execution/refresh.rs, crates/kodstar-core/src/infrastructure/inventory/mod.rs.

use super::super::{
    analysis::{self, InitOptions},
    maintenance,
    query::metadata,
    workspace::{self, ProjectOptions, SelectedProject, Selection},
};
use super::refresh::{Leader, Published, Role};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, ErrorKind, Result},
    query::Refresh,
    results::{InitReport, MaintenanceReport, Progress, QueryMetadata},
};
use crate::infrastructure::{
    cache::{CacheStore, ProjectCache, locks::FileLock, now_seconds},
    index, installation, inventory,
    watch::Changes,
};
use rusqlite::Connection;
use std::time::Instant;

#[derive(Clone, Copy)]
pub(in crate::application) enum Plan<'a> {
    Init(&'a InitOptions),
    Read(Refresh, &'a crate::Engine, &'a crate::Query),
    Diagnostics(Refresh),
    Optional(Refresh),
    Watch,
    Detached,
}

pub(crate) struct ProjectContext {
    pub connection: Connection,
    writer: Option<FileLock>,
    pub(super) reader_key: Option<index::idle::Key>,
    pub(super) observer: Option<Changes>,
    pub cache: ProjectCache,
    pub selected: SelectedProject,
    pub report: Option<InitReport>,
    pub maintenance: Option<MaintenanceReport>,
    pub refresh: Refresh,
    full: bool,
    diagnostics: bool,
    watch: bool,
}

pub(crate) struct Context<'a> {
    pub store: &'a CacheStore,
    pub project: Option<ProjectContext>,
    leader: Option<Leader>,
    started: Instant,
    // Release the process lease only after closing the index and project lease.
    _installation: Option<FileLock>,
}

impl<'a> Context<'a> {
    pub(super) fn prepare(
        store: &'a CacheStore,
        options: &ProjectOptions,
        plan: Plan<'_>,
        cancel: &Cancellation,
    ) -> Result<Self> {
        let started = Instant::now();
        let (selection, refresh) = match plan {
            Plan::Init(options) => (Selection::Init(options.path.as_deref()), options.refresh()),
            Plan::Diagnostics(refresh) | Plan::Read(refresh, ..) | Plan::Optional(refresh) => {
                (Selection::Existing, refresh)
            }
            Plan::Watch => (Selection::Existing, Refresh::Metadata),
            Plan::Detached => (Selection::Existing, Refresh::None),
        };
        let init = matches!(plan, Plan::Init(_));
        let mut context = Self {
            _installation: installation::lease(store, false, cancel)?,
            store,
            project: None,
            leader: None,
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
        if context._installation.is_none() {
            context._installation = installation::lease(store, true, cancel)?;
        }
        let maintenance = maintenance::run(store, &selected, now_seconds()?, cancel)?;
        let writable = refresh != Refresh::None;
        let cache = store.acquire(&selected.root, writable, cancel)?;
        let mut published = None;
        if writable && let Plan::Read(_, engine, _) = plan {
            match engine.refreshes.join(&selected, refresh, cancel)? {
                Role::Lead(leader) => context.leader = Some(leader),
                Role::Follow(value) => published = Some(value),
            }
        }
        let database = cache.directory.join("index.sqlite");
        let writer = if writable && published.is_none() {
            let shared = context.leader.as_ref().map_or(cancel, |l| &l.cancel);
            let writer = cache.writer(shared)?;
            cache.initialize_record()?;
            Some(writer)
        } else {
            None
        };
        let budget = selected.settings.db_cache_bytes;
        let (connection, reader_key) = if let Plan::Read(_, engine, query) = plan
            && (writer.is_none() || database.is_file())
        {
            let reader = engine.readers.take(&database, &selected.root, budget)?;
            super::super::query::traversal::prepare_reader(&reader.0, query)?;
            reader
        } else {
            (
                index::open(&database, &selected.root, writer.is_some(), budget)?,
                None,
            )
        };
        let watch = matches!(plan, Plan::Watch);
        let observer = if watch {
            Some(Changes::start(
                &selected.root,
                &store.home,
                &selected.settings.exclude,
            )?)
        } else {
            None
        };
        if init {
            installation::register(store, &selected.root, &selected.identity)?;
        }
        let mut project = ProjectContext {
            connection,
            reader_key,
            writer,
            cache,
            selected,
            report: None,
            maintenance,
            refresh,
            full: matches!(plan, Plan::Init(o) if o.full),
            watch,
            observer,
            diagnostics: matches!(plan, Plan::Diagnostics(_)),
        };
        if !writable || published.is_some() {
            project.pin(published.as_deref())?;
            project.cache.touch()?;
        }
        context.project = Some(project);
        Ok(context)
    }

    pub(super) fn synchronize(
        &mut self,
        cancel: &Cancellation,
        progress: &mut dyn FnMut(&Progress) -> Result<()>,
    ) -> Result<()> {
        let Some(project) = &mut self.project else {
            return Ok(());
        };
        if !project.connection.is_autocommit() {
            return Ok(());
        }
        let leader = self.leader.take();
        let shared = leader.as_ref().map_or(cancel, |leader| &leader.cancel);
        let _scope = index::BusyScope::enter(shared);
        let mut delivery = Ok(());
        let result = project.update(
            self.store,
            self.started,
            leader.as_ref(),
            shared,
            &mut |event| {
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
            },
        );
        if let Some(leader) = leader {
            leader.finish(result.as_ref().map(|_| ()), Some(project));
            delivery?;
            cancel.check()?;
        }
        self.started = Instant::now();
        result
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
        metadata::read(
            &project.connection,
            &project.selected,
            project.refresh,
            project.maintenance.clone(),
        )
    }
}

impl ProjectContext {
    // Pin the WAL generation before releasing publication ownership. No writer
    // lock is held while emitting rows, including to a slow or blocked sink.
    fn pin(&mut self, expected: Option<&Published>) -> Result<()> {
        self.connection.execute_batch("BEGIN")?;
        let state = index::metadata::binding(&self.connection)?;
        if state.generation > 0 && state.root_identity.as_deref() != Some(&self.selected.identity) {
            return Err(Error::operation(
                "analysis belongs to a different directory; run kodstar init",
            ));
        }
        if let Some(saved) = expected
            && (state.generation != saved.generation
                || state.source_token.as_deref() != Some(&saved.token)
                || state.config != analysis::fingerprint(&self.selected.settings)?
                || state.error.is_some())
        {
            return Err(Error::operation(
                "analysis changed before shared read; retry query",
            ));
        }
        Ok(())
    }

    fn update(
        &mut self,
        store: &CacheStore,
        started: Instant,
        leader: Option<&Leader>,
        cancel: &Cancellation,
        progress: &mut dyn FnMut(&Progress) -> Result<()>,
    ) -> Result<()> {
        progress(&Progress::phase("lock"))?;
        let _writer = match self.writer.take() {
            Some(writer) => writer,
            None => self.cache.writer(cancel)?,
        };
        if let Some(leader) = leader {
            leader.seal();
        }
        progress(&Progress::phase("capture"))?;
        if installation::project_identity(&self.selected.root)? != self.selected.identity {
            return Err(Error::operation("project directory changed before refresh"));
        }
        self.selected.snapshot = Some(inventory::refresh(
            &self.selected.root,
            &store.home,
            &self.cache.directory,
            &self.selected.settings,
            self.refresh == Refresh::Verify,
            cancel,
        )?);
        if installation::project_identity(&self.selected.root)? != self.selected.identity {
            return Err(Error::operation("project directory changed during refresh"));
        }
        let outcome = analysis::run(
            analysis::Session {
                selected: &self.selected,
                cache: &self.cache,
                database: &self.cache.directory.join("index.sqlite"),
                started,
                maintenance: self.maintenance.clone(),
            },
            &mut self.connection,
            self.full,
            cancel,
            progress,
        );
        match outcome {
            Ok(report) => self.report = Some(report),
            Err(error) if self.diagnostics && error.kind != ErrorKind::Cancelled => {
                index::metadata::failed(&self.connection, &error)?;
            }
            Err(error) => return Err(error),
        }
        if !self.watch {
            self.pin(None)?;
        }
        self.cache.touch()
    }
}

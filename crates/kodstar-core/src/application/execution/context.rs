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
    cache::{inspection, now_seconds},
    filesystem::locks::FileLock,
    index, installation, inventory,
    project::storage::ProjectCache,
};
use rusqlite::Connection;
use std::time::Instant;

#[derive(Clone, Copy)]
pub(in crate::application) enum Plan<'a> {
    Init(&'a InitOptions),
    Read(Refresh, &'a crate::Query),
    Diagnostics(Refresh),
    Optional(Refresh),
    Watch,
    Detached,
}

pub(crate) struct ProjectContext {
    pub connection: Connection,
    preview: Option<super::demand::Preview>,
    writer: Option<FileLock>,
    pub(super) reader_key: Option<index::idle::Key>,
    pub(super) watch: Option<super::watch::Watch>,
    pub cache: ProjectCache,
    pub selected: SelectedProject,
    pub report: Option<InitReport>,
    pub maintenance: Option<MaintenanceReport>,
    pub refresh: Refresh,
    full: bool,
    init: bool,
    diagnostics: bool,
}

pub(crate) struct Context<'a> {
    pub engine: &'a crate::Engine,
    pub project: Option<ProjectContext>,
    leader: Option<Leader>,
    started: Instant,
    // Release the process lease only after closing the index and project lease.
    _installation: Option<FileLock>,
}

impl<'a> Context<'a> {
    pub(super) fn prepare(
        engine: &'a crate::Engine,
        options: &ProjectOptions,
        plan: Plan<'_>,
        cancel: &Cancellation,
    ) -> Result<Self> {
        let store = &engine.cache;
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
            engine,
            project: None,
            leader: None,
            started,
        };
        if matches!(plan, Plan::Detached) {
            return Ok(context);
        }
        let mut selected = match workspace::select(engine, options, selection, cancel) {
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
        let cache = ProjectCache::acquire(
            &selected.root,
            &selected.identity,
            selected.initialized,
            store.bound.as_deref(),
            cancel,
        )?;
        if let Plan::Read(Refresh::Metadata, query) = plan
            && let Some(lease) = engine.building.claim(&mut selected, query)?
        {
            let (preview, connection) = super::demand::Preview::open(lease, &selected)?;
            context.project = Some(ProjectContext {
                connection,
                preview: Some(preview),
                writer: None,
                reader_key: None,
                watch: None,
                cache,
                selected,
                report: None,
                maintenance: None,
                refresh,
                full: false,
                init: false,
                diagnostics: false,
            });
            return Ok(context);
        }
        let maintenance = if matches!(plan, Plan::Watch) {
            None
        } else {
            maintenance::run(store, &selected, now_seconds()?, cancel)?
        };
        if let Plan::Read(Refresh::Metadata, query) = plan
            && let Some((connection, reader_key)) =
                super::reads::pin_current(engine, &selected, &cache, query, cancel)?
        {
            let mut ready = ProjectContext {
                connection,
                preview: None,
                writer: None,
                reader_key,
                watch: None,
                cache,
                selected,
                report: None,
                maintenance,
                refresh,
                full: false,
                init: false,
                diagnostics: false,
            };
            ready.cache.touch()?;
            context.project = Some(ready);
            return Ok(context);
        }
        let writable = refresh != Refresh::None;
        let mut published = None;
        if writable && let Plan::Read(_, _) = plan {
            match engine.refreshes.join(&selected, refresh, cancel)? {
                Role::Lead(leader) => context.leader = Some(leader),
                Role::Follow(value) => published = Some(value),
            }
        }
        let database = &cache.database;
        let writer = if writable && published.is_none() {
            let shared = context.leader.as_ref().map_or(cancel, |l| &l.cancel);
            Some(cache.writer(shared)?)
        } else {
            None
        };
        // A previous initializer may have published a database while we waited.
        let existing = inspection::verify_files(&cache.directory, inspection::INDEX_FILES)?;
        if writer.is_none() && existing.is_none() {
            if matches!(plan, Plan::Optional(Refresh::None)) {
                return Ok(context);
            }
            return Err(Error::not_found("no index found; run kodstar init first"));
        }
        let budget = selected.settings.db_cache_bytes;
        let (connection, reader_key) = if let Plan::Read(_, query) = plan
            && let Some(metadata) = existing
        {
            let reader = engine
                .readers
                .take(database, &selected.root, budget, &metadata)?;
            super::super::query::traversal::prepare_reader(&reader.0, query)?;
            reader
        } else {
            (
                index::open(database, &selected.root, writer.is_some(), budget)?,
                None,
            )
        };
        let watch = if matches!(plan, Plan::Watch) {
            Some(super::watch::Watch::start(options, &selected, store)?)
        } else {
            None
        };
        let mut project = ProjectContext {
            connection,
            preview: None,
            reader_key,
            writer,
            cache,
            selected,
            report: None,
            maintenance,
            refresh,
            full: matches!(plan, Plan::Init(o) if o.full),
            watch,
            init,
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
        if let Some(preview) = &project.preview {
            return preview.build(
                self.engine,
                &mut project.selected,
                &project.cache,
                &mut project.connection,
                cancel,
            );
        }
        if !project.connection.is_autocommit() {
            return Ok(());
        }
        let leader = self.leader.take();
        let shared = leader.as_ref().map_or(cancel, |leader| &leader.cancel);
        let _scope = index::runtime::BusyScope::enter(shared);
        let mut delivery = Ok(());
        let result = project.update(
            self.engine,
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
        if state.root != self.selected.root.as_os_str().as_encoded_bytes() {
            return Err(Error::operation(
                "project moved; run kodstar init or refresh before reading saved results",
            ));
        }
        if state.generation > 0 && state.root_identity.as_deref() != Some(&self.selected.identity) {
            return Err(Error::operation(
                "analysis belongs to a different directory; run kodstar init",
            ));
        }
        if let Some(saved) = expected
            && (state.generation != saved.generation
                || state.source_token.as_deref() != Some(&saved.token)
                || state.config != self.selected.settings.fingerprint()?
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
        engine: &crate::Engine,
        started: Instant,
        leader: Option<&Leader>,
        cancel: &Cancellation,
        progress: &mut dyn FnMut(&Progress) -> Result<()>,
    ) -> Result<()> {
        let store = &engine.cache;
        progress(&Progress::phase("lock"))?;
        let writer = match self.writer.take() {
            Some(writer) => writer,
            None => self.cache.writer(cancel)?,
        };
        if let Some(leader) = leader {
            leader.seal();
        }
        progress(&Progress::phase("capture"))?;
        if crate::infrastructure::filesystem::project_identity(&self.selected.root)?
            != self.selected.identity
        {
            return Err(Error::operation("project directory changed before refresh"));
        }
        if let Some(watch) = &mut self.watch {
            watch.reload(engine, &mut self.selected, &self.connection, cancel)?;
        }
        self.selected.snapshot = Some(inventory::refresh(
            &self.selected.root,
            &store.home,
            &self.cache.directory,
            &self.selected.settings,
            self.refresh == Refresh::Verify,
            cancel,
        )?);
        self.cache.verify()?;
        if crate::infrastructure::filesystem::project_identity(&self.selected.root)?
            != self.selected.identity
        {
            return Err(Error::operation("project directory changed during refresh"));
        }
        let _offer = if self.init && index::metadata::revision(&self.connection)?.0 == 0 {
            Some(engine.building.offer(&self.selected)?)
        } else {
            None
        };
        let outcome = analysis::run(
            analysis::Session {
                database: &self.cache.database,
                memo: &engine.functions,
                selected: &self.selected,
                cache: &self.cache,
                started,
            },
            &mut self.connection,
            self.full,
            cancel,
            progress,
        );
        let published = match outcome {
            Ok(result) => Some(result),
            Err(error) if self.diagnostics && error.kind != ErrorKind::Cancelled => {
                index::metadata::failed(&self.connection, &error)?;
                None
            }
            Err(error) => return Err(error),
        };
        if self.watch.is_none() {
            self.pin(None)?;
        }
        self.cache.touch()?;
        drop(writer);
        if self.watch.is_some() {
            // A watch may have reloaded the global retention policy. Never
            // clean other projects with stale settings or hold up this writer.
            self.maintenance = maintenance::run(store, &self.selected, now_seconds()?, cancel)?;
        }
        if let Some(analysis::Outcome {
            mut report,
            moved_from,
        }) = published
        {
            // A shared catalog is a locator only. Publish it after the local
            // commit and outside the writer lease, including on explicit retry.
            if (self.init || moved_from.is_some() || (report.changed && report.generation == 1))
                && let Err(error) = crate::infrastructure::cache::registry::register(
                    store,
                    &self.selected.root,
                    &self.selected.identity,
                    moved_from.as_deref(),
                )
            {
                cancel.check()?;
                tracing::warn!(%error,"shared catalog unavailable after local publication");
                maintenance::record_registration_failure(&mut self.maintenance, report.indexed_at);
            }
            report.maintenance = self.maintenance.clone();
            self.report = Some(report);
        }
        Ok(())
    }
}

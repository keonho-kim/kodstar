// Purpose: CLI와 두 서버가 공유하는 명령의 검증·실행과 결과 전달.
// Pattern: Command Dispatcher.
// Usage: CLI·JSONL·MCP가 파싱한 Command를 Engine::execute에 전달.
// Related: crates/kodstar-core/src/application/execution/mod.rs, crates/kodstar-core/src/application/execution/reads.rs, crates/kodstar-core/src/application/engine.rs.

use super::{Request, context::Plan, reads, watch};
use crate::application::{
    analysis::InitOptions,
    cache::{self, CacheRequest},
    engine::Engine,
    history,
    workspace::ProjectOptions,
};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
    history::HistoryRequest,
    query::{Query, QueryOptions, Refresh},
    results::{InitReport, Progress, QueryRow, QuerySink, QuerySummary},
};

pub struct QueryRequest {
    pub query: Query,
    pub options: QueryOptions,
}

/// Parsed requests own their inputs while queued by a transport.
pub enum Command {
    History(HistoryRequest),
    Init(InitOptions),
    Query(Box<QueryRequest>),
    Status {
        doctor: bool,
        refresh: Refresh,
    },
    Languages {
        refresh: Refresh,
    },
    Cache {
        request: CacheRequest,
        refresh: Refresh,
    },
    Watch,
}

impl Engine {
    pub fn execute(
        &self,
        project: &ProjectOptions,
        command: Command,
        cancel: &Cancellation,
        sink: &mut dyn QuerySink,
    ) -> Result<QuerySummary> {
        match command {
            Command::History(request) => self.history(project, &request, cancel, sink),
            Command::Init(options) => {
                let refresh = options.refresh();
                let report =
                    self.init(project, options, cancel, &mut |event| sink.progress(event))?;
                sink.begin(&report.metadata(refresh))?;
                let mut summary = QuerySummary {
                    complete: true,
                    result_count: 1,
                    unresolved_count: report.coverage.unresolved,
                    ..QuerySummary::default()
                };
                summary.include_coverage(&report.coverage);
                sink.row(&QueryRow::Init(report))?;
                sink.finish(&summary)?;
                Ok(summary)
            }
            Command::Query(request) => {
                self.query(project, &request.query, &request.options, cancel, sink)
            }
            Command::Status { doctor, refresh } => {
                let request = Request::start(self, project, cancel, "status")?;
                let plan = if !doctor && refresh == Refresh::None {
                    Plan::StoredStatus
                } else {
                    Plan::Diagnostics(refresh)
                };
                let mut context = request.prepare(plan, &mut |event| sink.progress(event))?;
                reads::status(context.required()?, doctor, &request.cancel, sink)
            }
            Command::Languages { refresh } => {
                let request = Request::start(self, project, cancel, "languages")?;
                let context =
                    request.prepare(Plan::Optional(refresh), &mut |event| sink.progress(event))?;
                reads::languages(&context, &request.cancel, sink)
            }
            Command::Cache { request, refresh } => {
                let scope = Request::start(self, project, cancel, "cache")?;
                let plan = match request {
                    CacheRequest::List => Plan::Optional(refresh),
                    _ if refresh == Refresh::None => Plan::Detached,
                    _ => {
                        return Err(Error::argument(
                            "cache recovery/cleanup does not accept refresh options",
                        ));
                    }
                };
                let context = scope.prepare(plan, &mut |event| sink.progress(event))?;
                cache::run(
                    &self.cache,
                    project,
                    request,
                    &scope.cancel,
                    sink,
                    context.project.as_ref().map(|project| &project.selected),
                    context.metadata(&scope.cancel)?,
                )
            }
            Command::Watch => {
                let request = Request::start(self, project, cancel, "watch")?;
                let mut context =
                    request.prepare(Plan::Watch, &mut |event| sink.progress(event))?;
                watch::run(&mut context, &request.cancel, sink)
            }
        }
    }

    pub fn init(
        &self,
        project: &ProjectOptions,
        options: InitOptions,
        cancel: &Cancellation,
        progress: &mut dyn FnMut(&Progress) -> Result<()>,
    ) -> Result<InitReport> {
        let request = Request::start(self, project, cancel, "init")?;
        let mut context = request.prepare(Plan::Init(&options), progress)?;
        context
            .required()?
            .report
            .take()
            .ok_or_else(|| Error::operation("initialization did not publish a report"))
    }

    pub fn history(
        &self,
        project: &ProjectOptions,
        request: &HistoryRequest,
        cancel: &Cancellation,
        sink: &mut dyn QuerySink,
    ) -> Result<QuerySummary> {
        let scope = Request::start(self, project, cancel, "history")?;
        history::run(&self.cache, project, request, &scope.cancel, sink)
    }

    pub fn query(
        &self,
        project: &ProjectOptions,
        query: &Query,
        options: &QueryOptions,
        cancel: &Cancellation,
        sink: &mut dyn QuerySink,
    ) -> Result<QuerySummary> {
        let request = Request::start(self, project, cancel, "query")?;
        options.validate(query)?;
        let plan = match (query, options.revision.as_deref(), options.refresh) {
            (Query::Changes { .. }, _, Refresh::None) => {
                Plan::Read(Refresh::None, query, &self.refreshes)
            }
            (Query::Changes { .. }, _, refresh) => Plan::Project(refresh),
            (_, Some(revision), Refresh::None) => Plan::StoredRevision(revision, query),
            (_, Some(revision), refresh) => Plan::Revision(revision, refresh),
            (_, None, refresh) => Plan::Read(refresh, query, &self.refreshes),
        };
        let mut context = request.prepare(plan, &mut |event| sink.progress(event))?;
        reads::query(context.required()?, query, options, &request.cancel, sink)
    }
}

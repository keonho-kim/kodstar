// Purpose: 초기화된 프로젝트 한 곳에 한정한 MCP 도구와 실행 예산.
// Pattern: Protocol Adapter.
// Usage: CLI serve가 명시적으로 선택한 MCP 전송에서만 실행.
// Related: crates/kodstar-cli/src/mcp/tools.rs, crates/kodstar-cli/src/mcp/result.rs, crates/kodstar-cli/src/mcp/http.rs, crates/kodstar-cli/src/mcp/stdio.rs.

mod host;
mod http;
mod result;
mod schema;
mod stdio;
mod tools;

use kodstar_core::{Cancellation, Command, Error, Refresh, Result};
use rmcp::{ErrorData, RoleServer, ServerHandler, model::*, service::RequestContext};
use schema::Access;
use std::{
    borrow::Cow, net::SocketAddr, path::PathBuf, process::ExitCode, sync::Arc, time::Duration,
};
use tokio::{
    sync::{Semaphore, watch},
    time::timeout,
};
use tools::Action;

const INPUT_LIMIT: usize = 65536;
const IO_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) struct Options {
    root: PathBuf,
    access: Access,
    bind: Option<SocketAddr>,
}
impl Options {
    pub(crate) fn parse(args: &clap::ArgMatches) -> Result<Self> {
        let root = args
            .get_one::<PathBuf>("root")
            .ok_or_else(|| Error::argument("MCP requires --root"))?
            .clone();
        let addr = args.get_one::<SocketAddr>("bind").copied();
        let bind = match args.get_one::<String>("transport").map(String::as_str) {
            Some("stdio") if addr.is_none() => None,
            Some("http") => {
                let addr = addr.unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 8765)));
                if !addr.ip().is_loopback() {
                    return Err(Error::argument("MCP HTTP requires a loopback address"));
                }
                Some(addr)
            }
            _ => {
                return Err(Error::argument(
                    "expected stdio or http; --bind requires http",
                ));
            }
        };
        let access = match args.get_one::<String>("access").map(String::as_str) {
            None | Some("current") => Access::Current,
            Some("write") => Access::Write,
            Some("admin") => Access::Admin,
            _ => return Err(Error::argument("invalid MCP access level")),
        };
        Ok(Self { root, bind, access })
    }
}

#[derive(Clone)]
struct Server {
    host: Arc<host::Host>,
    access: Access,
    queue: Arc<Semaphore>,
    workers: Arc<Semaphore>,
    updates: Arc<Semaphore>,
}

pub(crate) fn run(options: Options) -> Result<ExitCode> {
    let root = options
        .root
        .canonicalize()
        .map_err(|e| Error::caused_by("open MCP root", e))?;
    let server = Server {
        host: Arc::new(host::Host::open(root, options.access)?),
        access: options.access,
        queue: Arc::new(Semaphore::new(16)),
        workers: Arc::new(Semaphore::new(4)),
        updates: Arc::new(Semaphore::new(2)),
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(12)
        .enable_all()
        .build()
        .map_err(|e| Error::caused_by("start MCP runtime", e))?;
    runtime.block_on(async {
        match options.bind {
            Some(addr) => http::serve(server, addr).await,
            None => stdio::serve(server).await,
        }
    })?;
    Ok(ExitCode::SUCCESS)
}

async fn shutdown() -> Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term =
        signal(SignalKind::terminate()).map_err(|e| Error::caused_by("install SIGTERM", e))?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result.map_err(|e| Error::caused_by("listen for interrupt", e)),
        _ = term.recv() => Ok(())
    }
}

// A disconnected client can drop its future before the blocking worker exits.
// The worker owns the execution permit until the engine has released its locks.
struct Stop(Cancellation);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

async fn next_progress(events: &mut Option<watch::Receiver<&'static str>>) -> &'static str {
    if let Some(events) = events
        && events.changed().await.is_ok()
    {
        return *events.borrow_and_update();
    }
    // No progress token or the worker has closed its channel. Await its result instead.
    std::future::pending().await
}

impl Server {
    async fn execute(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> CallToolResult {
        let call = match tools::parse(
            &request.name,
            request.arguments.unwrap_or_default(),
            self.access,
        ) {
            Ok(command) => command,
            Err(message) => return result::error("invalid_arguments", &message, false),
        };
        let cached = match &call.action {
            Action::Run(Command::Query(req)) => req.options.refresh == Refresh::None,
            Action::Run(Command::Status {
                doctor: false,
                refresh: Refresh::None,
            }) => true,
            _ => false,
        };
        // A full queue of refreshes must not strand an idle worker reserved for reads.
        let acquire = async {
            if cached && let Ok(worker) = self.workers.clone().try_acquire_owned() {
                return Ok((None, worker));
            }
            let _queued = self.queue.try_acquire().map_err(|_| "MCP queue full")?;
            let update = if cached {
                None
            } else {
                Some(
                    self.updates
                        .clone()
                        .acquire_owned()
                        .await
                        .map_err(|_| "MCP queue closed")?,
                )
            };
            let worker = self
                .workers
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| "MCP queue closed")?;
            Ok((update, worker))
        };
        let permit = tokio::select! {
            biased;
            _ = ctx.ct.cancelled() => return result::error("cancelled", "request cancelled", false),
            result = timeout(IO_TIMEOUT, acquire) => match result {
                Ok(Ok(permit)) => permit,
                Ok(Err(reason)) => return result::error("busy", reason, true),
                Err(_) => return result::error("busy", "MCP queue timeout", true),
            }
        };
        let host = self.host.clone();
        let window = call.watch_seconds.map(Duration::from_secs);
        let timer = tokio::time::sleep(window.unwrap_or(Duration::from_secs(120)));
        tokio::pin!(timer);
        let stop = Stop(Cancellation::default());
        let cancel = stop.0.clone();
        let token = ctx.meta.get_progress_token();
        let (sender, mut events) = token.as_ref().map(|_| watch::channel("accepted")).unzip();
        let mut worker = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            host.execute(call, &cancel, sender)
        });
        let mut sequence = 0;
        loop {
            tokio::select! {
                biased;
                _ = ctx.ct.cancelled() => {
                    stop.0.cancel();
                    let _ = worker.await;
                    return result::error("cancelled", "request cancelled", false);
                }
                done = &mut worker => return done.unwrap_or_else(|_| {
                    result::error("worker_failed", "engine worker failed", false)
                }),
                _ = &mut timer, if window.is_some() => {
                    stop.0.cancel();
                    return worker.await.unwrap_or_else(|_| {
                        result::error("worker_failed", "watch worker failed", false)
                    });
                }
                phase = next_progress(&mut events) => {
                    if let Some(token) = token.clone() {
                        sequence += 1;
                        let progress = ProgressNotificationParam::new(token, f64::from(sequence))
                            .with_message(phase);
                        let sent = timeout(IO_TIMEOUT, ctx.peer.notify_progress(progress)).await;
                        if !matches!(sent, Ok(Ok(()))) {
                            return result::error("disconnected", "progress delivery failed", true);
                        }
                    }
                }
            }
        }
    }
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("kodstar", env!("CARGO_PKG_VERSION")))
            .with_instructions(schema::instructions(self.access))
    }
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Owned(vec![
            ProtocolVersion::V_2025_11_25,
            ProtocolVersion::V_2026_07_28,
        ])
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(schema::list(self.access)))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, ErrorData> {
        let reply = timeout(Duration::from_secs(120), self.execute(request, ctx))
            .await
            .unwrap_or_else(|_| result::error("timeout", "MCP request deadline exceeded", true));
        Ok(CallToolResponse::Complete(reply))
    }
}

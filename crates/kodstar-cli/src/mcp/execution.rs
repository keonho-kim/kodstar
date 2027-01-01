// Purpose: MCP 호출의 실행 슬롯·취소와 진행 알림을 작업자 종료에 맞춰 관리한다.
// Pattern: Bounded Execution.
// Usage: ServerHandler가 검증한 연결의 호출 요청을 전달한다.
// Related: crates/kodstar-cli/src/mcp/mod.rs, crates/kodstar-cli/src/mcp/host.rs, crates/kodstar-cli/src/mcp/tools.rs.

use super::{
    IO_TIMEOUT, Server, result,
    tools::{self, Action},
};
use kodstar_core::{Cancellation, Command, Refresh};
use rmcp::{
    RoleServer,
    model::{CallToolRequestParams, CallToolResult, ProgressNotificationParam},
    service::RequestContext,
};
use std::time::Duration;
use tokio::{
    sync::{OwnedSemaphorePermit, watch},
    time::timeout,
};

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
    // An update must own both permits until the blocking worker actually exits.
    async fn admit(
        &self,
        action: &Action,
    ) -> Result<(Option<OwnedSemaphorePermit>, OwnedSemaphorePermit), &'static str> {
        let cached = match action {
            Action::Run(Command::Query(req)) => req.options.refresh == Refresh::None,
            Action::Run(Command::Status {
                doctor: false,
                refresh: Refresh::None,
            }) => true,
            _ => false,
        };
        // A full queue of refreshes must not strand an idle worker reserved for reads.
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
    }

    pub(super) async fn execute(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> CallToolResult {
        let call = match tools::parse(
            &request.name,
            request.arguments.unwrap_or_default(),
            &self.catalog,
        ) {
            Ok(command) => command,
            Err(message) => return result::error("invalid_arguments", &message, false),
        };
        let permit = tokio::select! {
            biased;
            _ = ctx.ct.cancelled() => return result::error("cancelled", "request cancelled", false),
            result = timeout(IO_TIMEOUT, self.admit(&call.action)) => match result {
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

// Purpose: 프로젝트 바인딩과 세션 중 제거의 배타적 실행 및 종료 상태를 소유한다.
// Pattern: Resource Scope.
// Usage: MCP worker가 실행 슬롯을 확보한 뒤 동기 명령을 실행한다.
// Related: crates/kodstar-cli/src/mcp/mod.rs, crates/kodstar-cli/src/installation/mod.rs, crates/kodstar-core/src/application/engine.rs.

use super::{
    Access, result,
    tools::{Action, Call},
};
use kodstar_core::{
    CacheRequest, Cancellation, Command, Engine, ErrorKind, LocalDataLease, ProjectOptions, Result,
};
use rmcp::model::CallToolResult;
use serde_json::json;
use std::{path::PathBuf, sync::RwLock};
use tokio::sync::watch;

struct State {
    engine: Engine,
    lease: Option<LocalDataLease>,
    initialized: bool,
}

pub(super) struct Host {
    project: ProjectOptions,
    state: RwLock<State>,
}

impl Host {
    pub(super) fn open(root: PathBuf, access: Access) -> Result<Self> {
        let mut engine = Engine::from_environment()?;
        let lease = engine.hold_local_data(&Cancellation::default())?;
        let initialized = match engine.bind_project(&root) {
            Ok(()) => true,
            Err(e) if e.kind == ErrorKind::NotFound && access >= Access::Write => {
                if root
                    .join(".kodstar/repository.sqlite")
                    .try_exists()
                    .map_err(|err| kodstar_core::Error::caused_by("check project history", err))?
                {
                    return Err(e);
                }
                false
            }
            Err(e) => return Err(e),
        };
        let mut project = ProjectOptions::new(root.clone());
        project.root = Some(root);
        Ok(Self {
            project,
            state: RwLock::new(State {
                engine,
                lease: Some(lease),
                initialized,
            }),
        })
    }

    pub(super) fn execute(
        &self,
        call: Call,
        cancel: &Cancellation,
        sender: watch::Sender<&'static str>,
    ) -> CallToolResult {
        let busy = || result::error("busy", "another operation is active", true);
        let closed = || result::error("closed", "installation access has ended", false);
        if cancel.is_cancelled() {
            return result::error("cancelled", "request cancelled", false);
        }
        let command = match call.action {
            Action::Run(command) => command,
            Action::Uninstall => {
                let Ok(mut state) = self.state.try_write() else {
                    return busy();
                };
                let Some(lease) = state.lease.take() else {
                    return closed();
                };
                // No other local worker may start while we relinquish the shared lease.
                // The normal remover still checks other processes and every receipt.
                drop(lease);
                return match crate::installation::remove(true, cancel) {
                    Ok(()) => CallToolResult::structured(json!({"uninstalled":true})),
                    Err(_) => result::error(
                        "uninstall_failed",
                        "inspect local installation before restarting the server",
                        false,
                    ),
                };
            }
        };
        if matches!(command, Command::Init(_)) {
            let Ok(mut state) = self.state.try_write() else {
                return busy();
            };
            if state.lease.is_none() {
                return closed();
            }
            if !state.initialized {
                if let Err(e) = state.engine.bind_new_project(&self.project.cwd, cancel) {
                    return result::failure(e);
                }
                state.initialized = true;
            }
        }
        let Ok(state) = self.state.try_read() else {
            return busy();
        };
        if state.lease.is_none() {
            return closed();
        }
        if !state.initialized {
            return result::error("not_initialized", "initialize this project first", false);
        }
        let mut sink = result::Sink::new(call.limit, sender);
        if let Command::Cache {
            request: CacheRequest::Clean { all: true } | CacheRequest::Gc { dry_run: false },
            ..
        } = command
        {
            sink.finish_cleanup = true;
        }
        let outcome = state
            .engine
            .execute(&self.project, command, cancel, &mut sink);
        if call.watch_seconds.is_some()
            && outcome
                .as_ref()
                .is_err_and(|e| e.kind == ErrorKind::Cancelled)
        {
            return sink.watch_result();
        }
        sink.result(outcome)
    }
}

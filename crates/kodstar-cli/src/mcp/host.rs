// Purpose: 프로젝트 바인딩과 세션 중 제거의 배타적 실행 및 종료 상태를 소유한다.
// Pattern: Resource Scope.
// Usage: MCP worker가 실행 슬롯을 확보한 뒤 동기 명령을 실행한다.
// Related: crates/kodstar-cli/src/mcp/mod.rs, crates/kodstar-cli/src/installation/mod.rs, crates/kodstar-core/src/application/engine.rs.

use super::{
    result,
    tools::{Action, Call},
};
use kodstar_core::{
    Cancellation, Command, Engine, ErrorKind, LocalDataLease, ProjectOptions, Refresh, Result,
};
use rmcp::model::CallToolResult;
use serde_json::json;
use std::{path::PathBuf, sync::RwLock};
use tokio::sync::watch;

struct State {
    engine: Engine,
    lease: Option<LocalDataLease>,
    initialized: std::sync::atomic::AtomicBool,
}

pub(super) struct Host {
    project: ProjectOptions,
    state: RwLock<State>,
    init: std::sync::Mutex<()>,
}

impl Host {
    pub(super) fn open(root: PathBuf) -> Result<Self> {
        let mut engine = Engine::from_environment()?;
        let lease = engine.hold_local_data(&Cancellation::default())?;
        let initialized = engine.bind_project(&root)?;
        let mut project = ProjectOptions::new(root.clone());
        project.root = Some(root);
        Ok(Self {
            project,
            init: Default::default(),
            state: RwLock::new(State {
                engine,
                lease: Some(lease),
                initialized: initialized.into(),
            }),
        })
    }

    pub(super) fn execute(
        &self,
        call: Call,
        cancel: &Cancellation,
        sender: Option<watch::Sender<&'static str>>,
    ) -> CallToolResult {
        let busy = || result::error("busy", "another operation is active", true);
        let closed = || result::error("closed", "installation access has ended", false);
        if cancel.is_cancelled() {
            return result::error("cancelled", "request cancelled", false);
        }
        let mut command = match call.action {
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
        let mut progress = |event: &kodstar_core::Progress| {
            if let Some(tx) = &sender {
                tx.send_replace(event.phase);
            }
            Ok(())
        };
        let mut sink = crate::agent::Sink::new(&mut command, crate::agent::MAX_ROWS, &mut progress);
        use std::sync::atomic::Ordering;
        let Ok(state) = self.state.try_read() else {
            return busy();
        };
        if state.lease.is_none() {
            return closed();
        }
        if matches!(command, Command::Init(_)) {
            let Ok(_writer) = self.init.try_lock() else {
                return busy();
            };
            let outcome = state
                .engine
                .execute(&self.project, command, cancel, &mut sink);
            if outcome.is_ok() {
                state.initialized.store(true, Ordering::Release);
            }
            return result::reply(sink.result(outcome));
        }
        let building = self.init.try_lock().is_err();
        if building && !matches!(command, Command::Query(_)) {
            return busy();
        }
        if !building && !state.initialized.load(Ordering::Acquire) {
            // Another client may have published an index since this host opened.
            let mut status = Command::Status {
                doctor: false,
                refresh: Refresh::None,
            };
            let mut discard = |_: &kodstar_core::Progress| Ok(());
            let mut probe = crate::agent::Sink::new(&mut status, 1, &mut discard);
            match state
                .engine
                .execute(&self.project, status, cancel, &mut probe)
            {
                Ok(_) => state.initialized.store(true, Ordering::Release),
                Err(e) => return result::failure(e),
            }
        }
        let outcome = state
            .engine
            .execute(&self.project, command, cancel, &mut sink);
        if call.watch_seconds.is_some()
            && outcome
                .as_ref()
                .is_err_and(|e| e.kind == ErrorKind::Cancelled)
        {
            return result::reply(sink.watch_result());
        }
        result::reply(sink.result(outcome))
    }
}

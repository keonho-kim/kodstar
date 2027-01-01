// Purpose: 같은 엔진에서 스캔 시작 전 도착한 동일 조건의 갱신을 공유한다.
// Pattern: Single Flight.
// Usage: 조회 준비가 등록하고 Context가 수집 직전에 닫고 공개 후 완료한다.
// Related: crates/kodstar-core/src/application/execution/context.rs, crates/kodstar-core/src/application/execution/commands.rs.

use super::context::ProjectContext;
use crate::application::workspace::SelectedProject;
use crate::{Cancellation, Error, ErrorKind, Refresh, Result};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[derive(Clone, Debug)]
pub(super) struct Published {
    pub token: String,
    pub generation: i64,
}

#[derive(Debug)]
struct Entry {
    root: PathBuf,
    identity: String,
    settings: [u8; 32],
    refresh: Refresh,
    clients: Arc<Mutex<Vec<Cancellation>>>,
    outcome: Mutex<Option<std::result::Result<Published, (ErrorKind, String)>>>,
    ready: Condvar,
}

#[derive(Clone, Debug, Default)]
pub(in crate::application) struct Refreshes(Arc<Mutex<Vec<Arc<Entry>>>>);

pub(super) struct Leader {
    table: Refreshes,
    entry: Arc<Entry>,
    pub cancel: Cancellation,
}

pub(super) enum Role {
    Lead(Leader),
    Follow(Box<Published>),
}

impl Refreshes {
    pub(super) fn join(
        &self,
        selected: &SelectedProject,
        refresh: Refresh,
        cancel: &Cancellation,
    ) -> Result<Role> {
        let settings = *blake3::hash(
            &serde_json::to_vec(&(selected.auto_jobs, &selected.settings))
                .map_err(|e| Error::caused_by("encode refresh settings", e))?,
        )
        .as_bytes();
        let mut table = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = table
            .iter()
            .find(|e| {
                e.root == selected.root
                    && e.identity == selected.identity
                    && e.settings == settings
                    && e.refresh == refresh
            })
            .cloned()
        else {
            let clients = Arc::new(Mutex::new(vec![cancel.clone()]));
            let entry = Arc::new(Entry {
                root: selected.root.clone(),
                identity: selected.identity.clone(),
                settings,
                refresh,
                clients: clients.clone(),
                outcome: Mutex::new(None),
                ready: Condvar::new(),
            });
            table.push(entry.clone());
            return Ok(Role::Lead(Leader {
                table: self.clone(),
                entry,
                cancel: cancel.group(clients),
            }));
        };
        entry
            .clients
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(cancel.clone());
        drop(table);
        let mut state = entry.outcome.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            cancel.check()?;
            match state.as_ref() {
                Some(Ok(published)) => return Ok(Role::Follow(Box::new(published.clone()))),
                Some(Err((kind, message))) => return Err(Error::new(*kind, message.clone())),
                None => {
                    state = entry
                        .ready
                        .wait_timeout(state, Duration::from_millis(20))
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
            }
        }
    }
}

impl Leader {
    // Entry zero is the leader. A failed sink must not cancel its caller's reusable token.
    pub(super) fn detach_caller(&self) {
        self.entry
            .clients
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .swap_remove(0);
    }

    pub(super) fn seal(&self) {
        self.table
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|e| !Arc::ptr_eq(e, &self.entry));
    }

    pub(super) fn finish(
        self,
        result: std::result::Result<(), &Error>,
        project: Option<&ProjectContext>,
    ) {
        let outcome = match result {
            Err(error) => Err((error.kind, error.to_string())),
            Ok(()) => project
                .and_then(|p| {
                    Some(Published {
                        generation: p.report.as_ref()?.generation,
                        token: p.selected.snapshot.as_ref()?.token().to_owned(),
                    })
                })
                .ok_or_else(|| {
                    (
                        ErrorKind::Operation,
                        "missing published generation".to_owned(),
                    )
                }),
        };
        *self.entry.outcome.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);
    }
}

impl Drop for Leader {
    fn drop(&mut self) {
        self.seal();
        let mut state = self.entry.outcome.lock().unwrap_or_else(|e| e.into_inner());
        state.get_or_insert_with(|| {
            Err((
                ErrorKind::Operation,
                "refresh interrupted during preparation".into(),
            ))
        });
        self.entry.ready.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a_cancelled_participant_does_not_abort_shared_work_or_swallow_failures() -> Result<()> {
        let table = Refreshes::default();
        let project = SelectedProject {
            root: "/project".into(),
            cwd: "/project".into(),
            settings: Default::default(),
            auto_jobs: false,
            snapshot: None,
            identity: "test".into(),
            initialized: true,
        };
        // The default and an explicit two-worker cap have the same numeric
        // settings, but only the former may widen a large initial load.
        let automatic = SelectedProject {
            auto_jobs: true,
            ..project.clone()
        };
        let lead = table.join(&automatic, Refresh::Metadata, &Cancellation::default())?;
        std::thread::scope(|scope| {
            let (send, receive) = std::sync::mpsc::channel();
            let table = &table;
            let fixed = &project;
            scope.spawn(move || {
                let role = table.join(fixed, Refresh::Metadata, &Cancellation::default());
                let _ = send.send(role);
            });
            let independent = receive.recv_timeout(Duration::from_secs(5));
            drop(lead);
            assert!(matches!(independent, Ok(Ok(Role::Lead(_)))));
        });
        let first = Cancellation::default();
        let second = Cancellation::default();
        let Role::Lead(leader) = table.join(&project, Refresh::Metadata, &first)? else {
            panic!("initial request must lead")
        };
        std::thread::scope(|scope| {
            let other = scope.spawn(|| table.join(&project, Refresh::Metadata, &second));
            let deadline = Instant::now() + Duration::from_secs(5);
            while leader.entry.clients.lock().unwrap().len() < 2 {
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            first.cancel();
            assert!(!leader.cancel.is_cancelled());
            leader.seal();
            let next = table.join(&project, Refresh::Metadata, &Cancellation::default())?;
            assert!(matches!(next, Role::Lead(_)));
            leader.finish(Err(&Error::operation("registration failed")), None);
            let Err(error) = other.join().expect("waiting query") else {
                panic!("failure was not propagated");
            };
            assert_eq!(error.to_string(), "registration failed");
            Ok(())
        })
    }
}

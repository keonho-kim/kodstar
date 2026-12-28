// Purpose: JSONL 요청을 검증하고 활성 ID를 등록·취소하며 대기열이 찰 때 등록을 회수한다.
// Pattern: Bounded Dispatcher.
// Usage: session이 입력을 전달하고 worker는 작업 완료 시 활성 ID를 제거한다.
// Related: crates/kodstar-cli/src/session/protocol.rs, crates/kodstar-cli/src/session/worker.rs, crates/kodstar-cli/src/session/output.rs.

use super::{
    input::{Frame, Input},
    output::Output,
    protocol::{self, Id, Operation, Work},
};
use kodstar_core::{Cancellation, Error, ErrorKind, Result};
use std::{
    collections::{HashMap, hash_map::Entry},
    path::Path,
    sync::{Mutex, MutexGuard, mpsc},
};

#[derive(Default)]
pub(super) struct Active(Mutex<HashMap<Id, Cancellation>>);

pub(super) struct Job {
    pub id: Id,
    pub work: Work,
    pub cancel: Cancellation,
}

impl Active {
    fn lock(&self) -> Result<MutexGuard<'_, HashMap<Id, Cancellation>>> {
        self.0
            .lock()
            .map_err(|_| Error::new(ErrorKind::Operation, "session request registry poisoned"))
    }

    fn submit(&self, jobs: &mpsc::SyncSender<Job>, id: Id, work: Work) -> Result<()> {
        let cancel = crate::signals::cancellation();
        let mut registry = self.lock()?;
        let Entry::Vacant(slot) = registry.entry(id.clone()) else {
            return Err(Error::argument("request id is already active"));
        };
        slot.insert(cancel.clone());
        // A non-blocking send makes registration and rollback atomic with
        // respect to completion. Never write a response under this lock.
        match jobs.try_send(Job { id, work, cancel }) {
            Ok(()) => Ok(()),
            Err(mpsc::TrySendError::Full(job)) => {
                registry.remove(&job.id);
                Err(Error::new(
                    ErrorKind::Limit,
                    "session queue is full; request was not executed",
                ))
            }
            Err(mpsc::TrySendError::Disconnected(job)) => {
                registry.remove(&job.id);
                Err(Error::new(ErrorKind::Operation, "session worker closed"))
            }
        }
    }

    pub(super) fn finish(&self, id: &Id) -> Result<()> {
        if self.lock()?.remove(id).is_none() {
            return Err(Error::new(
                ErrorKind::Operation,
                "unregistered session completion",
            ));
        }
        Ok(())
    }

    pub(super) fn cancel_all(&self) {
        let registry = self.0.lock().unwrap_or_else(|e| e.into_inner());
        for token in registry.values() {
            token.cancel();
        }
    }
}

pub(super) enum End {
    Eof,
    Shutdown,
}

pub(super) fn run(
    cwd: &Path,
    jobs: &mpsc::SyncSender<Job>,
    active: &Active,
    output: &Output,
    process: &Cancellation,
) -> Result<End> {
    let mut input = Input::new();
    while let Some(frame) = input.next(process)? {
        let frame = match frame {
            Frame::Data(frame) if frame.iter().all(u8::is_ascii_whitespace) => continue,
            Frame::Data(frame) => frame,
            Frame::TooLong => {
                output.reject(None, &Error::argument("session frame exceeds 65536 bytes"))?;
                continue;
            }
        };
        let request = match protocol::decode(frame, cwd) {
            Ok(request) => request,
            Err(rejected) => {
                output.reject(rejected.id.as_ref(), &rejected.error)?;
                continue;
            }
        };
        match request.operation {
            Operation::Cancel(target) => {
                let token = active.lock()?.get(&target).cloned();
                if let Some(token) = token {
                    token.cancel();
                    output.complete(Some(&request.id), 0)?;
                } else {
                    output.reject(
                        Some(&request.id),
                        &Error::new(ErrorKind::NotFound, "request is not active"),
                    )?;
                }
            }
            Operation::Shutdown => {
                active.cancel_all();
                output.complete(Some(&request.id), 0)?;
                return Ok(End::Shutdown);
            }
            Operation::Run(work) => {
                if let Err(error) = active.submit(jobs, request.id.clone(), *work) {
                    if error.kind == ErrorKind::Operation {
                        return Err(error);
                    }
                    output.reject(Some(&request.id), &error)?;
                }
            }
        }
    }
    Ok(End::Eof)
}

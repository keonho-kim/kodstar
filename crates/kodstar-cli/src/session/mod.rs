// Purpose: JSONL 세션의 입출력·작업자 시작과 종료 순서를 관리한다.
// Pattern: Coordinator.
// Usage: serve --stdio 실행이 세션 전체 수명을 소유.
// Related: crates/kodstar-cli/src/session/dispatch.rs, crates/kodstar-cli/src/session/output.rs, crates/kodstar-cli/src/session/worker.rs.

mod dispatch;
mod frame;
pub(crate) mod input;
mod output;
mod protocol;
pub(crate) mod query;
pub(crate) mod transport;
mod worker;
use dispatch::{Active, End};
use kodstar_core::{Cancellation, Engine, Error, ErrorKind, Result};
use output::Output;
use std::sync::mpsc;

pub(crate) fn run(process: &Cancellation) -> Result<()> {
    let cwd = std::env::current_dir()
        .map_err(|error| Error::caused_by("read session current directory", error))?;
    let engine = Engine::from_environment()?;
    let active = Active::default();
    let (output, transport) = Output::new(process)?;
    let (sender, receiver) = mpsc::sync_channel(2);
    std::thread::scope(|scope| {
        let transport_stop = process.clone();
        let writer = scope.spawn(move || {
            let outcome = transport.run();
            if outcome.is_err() {
                transport_stop.cancel();
            }
            outcome
        });
        let worker_output = output.clone();
        let worker_active = &active;
        let worker_stop = process.clone();
        let subscriber = tracing::dispatcher::get_default(Clone::clone);
        let worker = scope.spawn(move || {
            tracing::dispatcher::with_default(&subscriber, || {
                worker::run(engine, receiver, worker_output, worker_active, worker_stop)
            })
        });
        let outcome = dispatch::run(&cwd, &sender, &active, &output, process);
        if outcome.is_err() {
            active.cancel_all();
            process.cancel();
        }
        drop(sender);
        let joined = worker.join().unwrap_or_else(|_| {
            process.cancel();
            Err(Error::new(ErrorKind::Operation, "session worker panicked"))
        });
        if matches!(outcome, Ok(End::Shutdown)) {
            output.closing();
        }
        drop(output);
        let written = writer
            .join()
            .unwrap_or_else(|_| Err(Error::new(ErrorKind::Operation, "session writer panicked")));
        let written = match written {
            Err(error) if error.kind != ErrorKind::Cancelled => return Err(error),
            other => other,
        };
        match outcome {
            Err(error) if error.kind != ErrorKind::Cancelled => Err(error),
            Err(error) => {
                joined?;
                Err(error)
            }
            Ok(_) => {
                joined?;
                written
            }
        }
    })
}

fn check(cancel: &Cancellation) -> Result<()> {
    if cancel.is_cancelled() {
        Err(Error::new(ErrorKind::Cancelled, "session cancelled"))
    } else {
        Ok(())
    }
}

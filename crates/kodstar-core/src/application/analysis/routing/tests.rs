// Purpose: 공용 큐의 취소 시 자원 반환 검증.
// Pattern: Concurrency Contract Test.
// Usage: routing unit tests가 결정적인 bounded channel 상태를 구성.
// Related: crates/kodstar-core/src/application/analysis/routing.rs, crates/kodstar-core/src/application/analysis/budget.rs.

use super::*;
use crate::{
    application::analysis::{budget::ByteBudget, events::InputKind},
    domain::languages::Language,
    infrastructure::index::write::FileRecord,
};
use std::sync::Arc;

fn work(kind: InputKind, bytes: &Arc<ByteBudget>) -> Result<Work> {
    Ok(Work {
        kind,
        record: FileRecord {
            path: "test.rs".into(),
            language: "rust".into(),
            module: String::new(),
            package: String::new(),
            content_hash: [0; 32],
            size: 0,
            status: "analyzed",
        },
        source: Vec::new(),
        previous: None,
        prefix: None,
        _input: bytes.reserve(1, &Cancellation::default())?,
    })
}

#[test]
fn full_queue_cancellation_joins_producer_and_releases_input_permits() -> Result<()> {
    let bytes = ByteBudget::new(2)?;
    let (general, rx) = channel::bounded(1);
    let router = Router { general };
    router.send(
        work(InputKind::Code(Language::Cpp), &bytes)?,
        &Cancellation::default(),
    )?;
    let next = work(InputKind::Code(Language::C), &bytes)?;
    let cancel = Cancellation::default();
    let worker_cancel = cancel.clone();
    let (started, ready) = channel::bounded(1);
    let (done, finished) = channel::bounded(1);
    let worker = std::thread::spawn(move || {
        started.send(()).unwrap();
        done.send(router.send(next, &worker_cancel)).unwrap();
    });
    ready
        .recv()
        .map_err(|e| Error::caused_by("producer ready", e))?;
    cancel.cancel();
    let outcome = finished.recv_timeout(Duration::from_secs(2));
    drop(rx);
    worker
        .join()
        .map_err(|_| Error::operation("input producer panicked"))?;
    assert!(
        matches!(outcome, Ok(Err(error)) if error.kind == crate::domain::diagnostics::ErrorKind::Cancelled)
    );
    let _all = bytes.reserve(2, &Cancellation::default())?;
    Ok(())
}

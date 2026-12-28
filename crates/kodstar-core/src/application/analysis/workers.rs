// Purpose: parser worker 수명·실패·취소와 파일별 배치 추출 실행.
// Pattern: Worker.
// Usage: pipeline이 scoped thread로 실행하고 종료를 기다림.
// Related: crates/kodstar-core/src/application/analysis/pipeline.rs, crates/kodstar-core/src/application/analysis/workers/extraction/batches.rs.

use super::events::{Event, Events};
use crate::domain::diagnostics::Error;
use crate::infrastructure::parse::ParseSession;
use crossbeam_channel as channel;

mod extraction;

pub(super) fn run(
    worker: usize,
    receiver: channel::Receiver<super::events::Work>,
    events: Events,
    fact_limit: usize,
    resources: super::resources::Resources,
) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _busy = crate::infrastructure::index::runtime::BusyScope::enter(&events.cancel);
        let mut parser = None;
        loop {
            if let Some(load) = &resources.load {
                load.wait(worker, &events.cancel);
            }
            if events.cancel.is_cancelled() {
                break;
            }
            let work = receiver.recv_timeout(std::time::Duration::from_millis(25));
            let work = match work {
                Ok(work) => work,
                Err(channel::RecvTimeoutError::Timeout) => continue,
                Err(channel::RecvTimeoutError::Disconnected) => {
                    if let Some(load) = &resources.load {
                        load.close();
                    }
                    break;
                }
            };
            {
                let parser = parser.get_or_insert_with(|| ParseSession::new(fact_limit));
                parser.begin_file(work.previous.is_some());
                let result = extraction::run(parser, &work, &events, fact_limit);
                parser.end_file();
                if let Err(error) = result {
                    if let Some(issue) = error.input.clone() {
                        events.send(Event::Failed {
                            record: work.record,
                            issue,
                            message: error.to_string(),
                        })?;
                    } else {
                        return Err(error);
                    }
                }
            }
            if let Some(load) = &resources.load {
                load.observe(events.sender.len(), !receiver.is_empty());
            }
        }
        Ok::<(), Error>(())
    }));
    match outcome {
        Err(_) => events.fail(Error::operation("analysis worker panicked")),
        Ok(Err(error)) => events.fail(error),
        Ok(Ok(())) => {}
    }
}

// Purpose: 공용 작업 큐의 입력 배정·배압·종료 전달.
// Pattern: Bounded Queue.
// Usage: pipeline이 큐를 소유하고 discovery·worker가 각 endpoint를 사용.
// Related: crates/kodstar-core/src/application/analysis/pipeline.rs, crates/kodstar-core/src/application/analysis/workers.rs.

use super::events::Work;
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use crossbeam_channel as channel;
use std::time::Duration;

pub(super) struct Router {
    pub general: channel::Sender<Work>,
}
impl Router {
    pub fn send(&self, mut work: Work, cancel: &Cancellation) -> Result<()> {
        loop {
            cancel.check()?;
            match self.general.send_timeout(work, Duration::from_millis(25)) {
                Ok(()) => return Ok(()),
                Err(channel::SendTimeoutError::Timeout(pending)) => work = pending,
                Err(channel::SendTimeoutError::Disconnected(_)) => {
                    return Err(Error::operation(
                        "analysis input owner closed before discovery finished",
                    ));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;

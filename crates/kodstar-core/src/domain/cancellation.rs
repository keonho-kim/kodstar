// Purpose: 공유 취소 신호와 취소 오류 확인.
// Pattern: Cancellation Token.
// Usage: 분석·조회·잠금 대기가 전달받아 확인.
// Related: crates/kodstar-core/src/domain/diagnostics.rs.

use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::diagnostics::{Error, ErrorKind, Result};

#[derive(Clone, Debug, Default)]
pub struct Cancellation {
    cancelled: Arc<AtomicBool>,
    repository: Option<Arc<str>>,
    participants: Option<Arc<Mutex<Vec<Cancellation>>>>,
    wait: Arc<WaitBudget>,
    external: Option<&'static AtomicBool>,
}

#[derive(Debug)]
struct WaitBudget {
    spent: AtomicU64,
    limit: AtomicU64,
}

impl Default for WaitBudget {
    fn default() -> Self {
        Self {
            spent: AtomicU64::new(0),
            limit: AtomicU64::new(5_000_000),
        }
    }
}

impl Cancellation {
    pub(crate) fn request(&self) -> Self {
        Self {
            wait: Arc::default(),
            ..self.clone()
        }
    }

    pub(crate) fn bind(&mut self, identity: Arc<str>) {
        self.repository = Some(identity);
    }

    pub(crate) fn expected_repository(&self) -> Option<&str> {
        self.repository.as_deref()
    }

    pub(crate) fn group(&self, participants: Arc<Mutex<Vec<Self>>>) -> Self {
        Self {
            participants: Some(participants),
            cancelled: Arc::default(),
            external: None,
            ..self.clone()
        }
    }

    pub(crate) fn set_lock_timeout(&self, ms: u64) {
        self.wait.limit.store(ms * 1000, Ordering::Relaxed);
    }

    pub(crate) fn lock_wait_ms(&self) -> u64 {
        self.wait.spent.load(Ordering::Relaxed) / 1000
    }

    pub(crate) fn wait_for_lock(&self, target: &str, interval_us: u64) -> Result<()> {
        self.check()?;
        let spent = self.wait.spent.load(Ordering::Relaxed);
        let remaining = self
            .wait
            .limit
            .load(Ordering::Relaxed)
            .saturating_sub(spent);
        if remaining == 0 {
            return Err(Error::operation(format!(
                "lock timeout waiting for {target} ({} ms cumulative)",
                spent / 1000
            )));
        }
        let start = Instant::now();
        std::thread::sleep(Duration::from_micros(remaining.min(interval_us)));
        self.wait
            .spent
            .fetch_add(start.elapsed().as_micros() as u64, Ordering::Relaxed);
        self.check()
    }

    /// Observe an explicitly supplied process-lifetime signal flag without owning a background thread.
    pub fn observing(flag: &'static AtomicBool) -> Self {
        Self {
            external: Some(flag),
            ..Self::default()
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
            || self.participants.as_ref().is_some_and(|group| {
                group
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .all(Self::is_cancelled)
            })
            || self
                .external
                .is_some_and(|flag| flag.load(Ordering::Acquire))
    }

    pub(crate) fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(Error::new(ErrorKind::Cancelled, "operation cancelled"))
        } else {
            Ok(())
        }
    }
}

// Purpose: 자동 파싱에서 입력 적체와 writer 큐의 압력에 따라 보조 작업자를 조절한다.
// Pattern: Adaptive Concurrency Limit.
// Usage: workers가 작업 경계에서 대기하고 큐 상태와 종료를 알린다.
// Related: crates/kodstar-core/src/application/analysis/resources.rs, crates/kodstar-core/src/application/analysis/workers.rs.

use crate::domain::cancellation::Cancellation;
use std::sync::{Condvar, Mutex};
use std::time::Duration;

pub(in crate::application::analysis) struct Control {
    ceiling: usize,
    active: Mutex<Option<usize>>,
    changed: Condvar,
}

impl Control {
    pub(super) fn new(ceiling: usize) -> Self {
        Self {
            ceiling,
            active: Mutex::new(Some(ceiling)),
            changed: Condvar::new(),
        }
    }

    // The first two workers never park. Parked
    // workers own neither an input nor any permits needed by the writer.
    pub(in crate::application::analysis) fn wait(&self, index: usize, cancel: &Cancellation) {
        if index < 2 {
            return;
        }
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        while active.is_some_and(|limit| index >= limit) && !cancel.is_cancelled() {
            active = self
                .changed
                .wait_timeout(active, Duration::from_millis(25))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    pub(in crate::application::analysis) fn observe(&self, queued: usize, inputs_ready: bool) {
        let mut state = self.active.lock().unwrap_or_else(|e| e.into_inner());
        let Some(active) = state.as_mut() else {
            return;
        };
        // The event queue has four slots per worker. Hysteresis keeps a
        // nearly full writer from immediately waking its producers again.
        if queued >= 3 * self.ceiling {
            *active = (*active / 2).max(2);
        } else if inputs_ready && queued <= self.ceiling && *active < self.ceiling {
            *active += 1;
            self.changed.notify_all();
        }
    }

    pub(in crate::application::analysis) fn close(&self) {
        // Once discovery closes, every receiver must drain or disconnect.
        *self.active.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.changed.notify_all();
    }
}

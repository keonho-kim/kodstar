// Purpose: 최초 전체 해석에서 작업자별 정렬 묶음을 병합해 사전과 역조회를 한 번에 기록한다.
// Pattern: External Merge Sort.
// Usage: Journal이 전체 분석의 조회 근거만 넘기며 SQL 중간 읽기나 예산 초과 시 순서대로 재생한다.
// Related: crates/kodstar-core/src/infrastructure/index/dependencies/initial.rs, crates/kodstar-core/src/infrastructure/index/dependencies/runs/stream.rs, crates/kodstar-core/src/infrastructure/index/dependencies/journal.rs.

mod postings;
mod stream;

use super::{compact::Layout, initial::Initial, publication, selection};
use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use rusqlite::{Connection, limits::Limit};
use std::{cmp::Reverse, collections::BinaryHeap};
use stream::{Head, Run, Store};

const CHUNK: usize = 1 << 20;
// Smaller worker batches must not reduce the volume eligible for merging.
// The head count stays bounded and runs from one worker share a file.
const MAX_RUNS: usize = (256 << 20) / CHUNK;

pub(crate) struct Runs {
    batch: Initial,
    store: Store,
    parts: Vec<Run>,
    cancel: Cancellation,
}

impl Runs {
    // Includes the output buffer and descriptors. Merge buffers replace the
    // worker scratch spaces after every reader has joined.
    pub(super) const OVERHEAD: usize = 128 << 10;
    pub(super) const BUDGET: usize = CHUNK + Self::OVERHEAD;
    pub(super) const MIN_LIMIT: usize = 8 << 20;

    pub(super) fn eligible(c: &Connection) -> Result<bool> {
        if c.is_autocommit() || (c.limit(Limit::SQLITE_LIMIT_LENGTH)? as usize) < Self::MIN_LIMIT {
            return Ok(false);
        }
        Ok(c.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM dictionary_blocks)
              AND NOT EXISTS(SELECT 1 FROM dictionary_routes)
              AND NOT EXISTS(SELECT 1 FROM lookup_pages)
              AND NOT EXISTS(SELECT 1 FROM resolution_dependencies)
              AND (SELECT count(*) FROM facts_rows) >= 4096",
            [],
            |r| r.get(0),
        )?)
    }

    pub(super) fn new(cancel: &Cancellation) -> Option<Self> {
        Some(Self {
            batch: Initial::empty(CHUNK, cancel),
            store: Store::new()?,
            parts: Vec::new(),
            cancel: cancel.clone(),
        })
    }

    // A failed allocation leaves the original buffer intact for SQL replay.
    // Transfer the vectors instead of allocating a second full-size chunk.
    pub(super) fn adopt(initial: &mut Option<Initial>) -> Option<Self> {
        let cancel = initial.as_ref()?.stream_token(stream::KEY)?.clone();
        let store = Store::new()?;
        Some(Self {
            batch: initial.take()?,
            store,
            parts: Vec::new(),
            cancel,
        })
    }

    pub(super) fn push(
        &mut self,
        file: i64,
        fact: i64,
        kind: &str,
        key: &str,
        found: bool,
    ) -> Result<bool> {
        if key.len() > stream::KEY || file <= 0 || fact <= 0 {
            return Ok(false);
        }
        if self.batch.push(file, fact, kind, key, found) {
            return Ok(true);
        }
        if self.parts.len() >= MAX_RUNS - 1 {
            return Ok(false);
        }
        self.drain()?;
        Ok(self.batch.push(file, fact, kind, key, found))
    }

    fn drain(&mut self) -> Result<()> {
        if let Some(run) = self.store.write(&mut self.batch, &self.cancel)? {
            self.parts.push(run);
        }
        Ok(())
    }

    pub(super) fn seal(&mut self) -> Result<()> {
        self.drain()?;
        self.batch = Initial::empty(CHUNK, &self.cancel);
        Ok(())
    }

    pub(super) fn append(&mut self, other: &mut Self) -> bool {
        if self.parts.len() + other.parts.len() > MAX_RUNS {
            return false;
        }
        self.parts.append(&mut other.parts);
        true
    }

    // A later recording for a fact/key replaces an earlier observation.
    // Each run is already deduplicated. Replay the runs in insertion order.
    pub(super) fn replay(
        self,
        mut write: impl FnMut(i64, &str, &str, bool) -> Result<()>,
    ) -> Result<()> {
        let mut head = Head::default();
        for run in self.parts {
            let mut input = run.reader(1);
            while input.advance(&mut head)? {
                self.cancel.check()?;
                write(head.fact.into(), &head.kind, head.key()?, head.found)?;
            }
        }
        self.batch.replay(write)
    }

    pub(super) fn publish(&mut self, c: &Connection) -> Result<bool> {
        self.seal()?;
        let count: usize = self.parts.iter().map(|r| r.count).sum();
        let limit = c.limit(Limit::SQLITE_LIMIT_LENGTH)? as usize;
        let capacity = (limit / 2).min(16 << 20) / size_of::<u64>();
        let Some(mut postings) = postings::Sorted::new(count, capacity) else {
            return Ok(false);
        };
        let (files, facts) = c.query_row(
            "SELECT coalesce((SELECT max(id) FROM files_rows),0),
                    coalesce((SELECT max(id) FROM facts_rows),0)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let Some(layout) = Layout::new(files, count as u64, facts) else {
            return Ok(false);
        };
        // All fallbacks precede the first dictionary mutation.
        selection::initialize(c)?;
        let mut keys = super::super::dictionary::initial::Writer::new(c)?;
        let readers = self.parts.len();
        let mut sources: Vec<_> = self.parts.drain(..).map(|r| r.reader(readers)).collect();
        let mut heap = BinaryHeap::with_capacity(sources.len());
        for (slot, source) in sources.iter_mut().enumerate() {
            let mut head = Head {
                slot,
                ..Head::default()
            };
            if source.advance(&mut head)? {
                heap.push(Reverse(head));
            }
        }
        while let Some(mut next) = heap.peek_mut() {
            self.cancel.check()?;
            let head = &mut next.0;
            let key = keys.intern(&head.kind, head.key()?)?;
            let item = layout.pack(head.file.into(), key as u64, head.fact.into(), head.found);
            postings.push(item)?;
            if !sources[head.slot].advance(head)? {
                std::collections::binary_heap::PeekMut::pop(next);
            }
        }
        keys.finish()?;
        drop(sources);
        tracing::info!(
            records = count,
            postings = postings.len(),
            "merged lookup evidence"
        );
        let sorted = postings.finish()?;
        let input = sorted.map(|value| {
            self.cancel.check()?;
            Ok(layout.unpack(value?))
        });
        publication::write_pages(c, input)?;
        publication::reset(c)?;
        Ok(true)
    }
}

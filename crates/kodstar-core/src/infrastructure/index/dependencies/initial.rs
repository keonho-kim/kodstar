// Purpose: 최초 분석의 조회 근거를 제한된 버퍼에서 정렬해 사전과 페이지에 전달.
// Pattern: Bounded Batch.
// Usage: Journals transfer supported batches to sorted runs or replay them for SQL readers.
// Related: crates/kodstar-core/src/infrastructure/index/dependencies/journal.rs, crates/kodstar-core/src/infrastructure/index/dependencies/publication.rs.

use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use rusqlite::Connection;
use smol_str::SmolStr;
use std::cmp::Reverse;

struct Entry {
    file: u32,
    fact: u32,
    start: u32,
    len: u16,
    kind: u8,
    found: bool,
}

impl Entry {
    fn key<'a>(&self, text: &'a str) -> &'a str {
        let start = self.start as usize;
        &text[start..start + self.len as usize]
    }
}

pub(super) struct Initial {
    entries: Vec<Entry>,
    text: String,
    kinds: Vec<SmolStr>,
    limit: usize,
    cancel: Cancellation,
}

impl Initial {
    pub(super) fn new(c: &Connection, limit: usize, cancel: &Cancellation) -> Result<Option<Self>> {
        if c.is_autocommit() || limit < 1 << 20 {
            return Ok(None);
        }
        // Single-pass Rust can publish directly. Parallel ranges use ordered runs.
        let eligible = c.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM dictionary_blocks)
             AND NOT EXISTS(SELECT 1 FROM dictionary_routes)
             AND NOT EXISTS(SELECT 1 FROM lookup_pages)
             AND NOT EXISTS(SELECT 1 FROM resolution_dependencies)
             AND NOT EXISTS(SELECT 1 FROM facts_rows WHERE language IS NOT
                (SELECT id FROM atoms WHERE value='rust'))
             AND (SELECT count(*) FROM facts_rows) <= ?1",
            [limit / size_of::<Entry>()],
            |r| r.get::<_, bool>(0),
        )?;
        Ok(eligible.then(|| Self::empty(limit, cancel)))
    }

    pub(super) fn empty(limit: usize, cancel: &Cancellation) -> Self {
        Self {
            entries: Vec::new(),
            text: String::new(),
            kinds: Vec::with_capacity(16),
            limit: limit.saturating_sub(16 * size_of::<SmolStr>()),
            cancel: cancel.clone(),
        }
    }

    pub(super) fn push(
        &mut self,
        file: i64,
        fact: i64,
        kind: &str,
        key: &str,
        found: bool,
    ) -> bool {
        let (Ok(file), Ok(fact), Ok(len)) = (
            u32::try_from(file),
            u32::try_from(fact),
            u16::try_from(key.len()),
        ) else {
            return false;
        };
        let kind = match self.kinds.iter().position(|k| k == kind) {
            Some(i) => i,
            None if self.kinds.len() < 16 && kind.len() <= 22 => {
                self.kinds.push(kind.into());
                self.kinds.len() - 1
            }
            None => return false,
        };
        // An offset also orders replacements of the same fact/key, even for empty keys.
        let bytes = key.len() + 1;
        let grow = self.entries.len() == self.entries.capacity();
        let extra = if grow { 4096 } else { 0 };
        let remaining = self
            .limit
            .saturating_sub((self.entries.capacity() + extra) * size_of::<Entry>());
        if remaining < self.text.capacity().max(self.text.len() + bytes) {
            return false;
        }
        if grow && self.entries.try_reserve_exact(extra).is_err() {
            return false;
        }
        if self.text.len() + bytes > self.text.capacity()
            && self
                .text
                .try_reserve_exact(bytes.max(65536).min(remaining - self.text.len()))
                .is_err()
        {
            return false;
        }
        if self.text.capacity() + self.entries.capacity() * size_of::<Entry>() > self.limit {
            return false;
        }
        self.entries.push(Entry {
            file,
            fact,
            start: self.text.len() as u32,
            len,
            kind: kind as u8,
            found,
        });
        self.text.push_str(key);
        self.text.push('\0');
        true
    }

    // The run format has a smaller key bound than the in-memory sorter.
    // Validate all earlier rows before transferring ownership or sorting.
    pub(super) fn stream_token(&self, max_key: usize) -> Option<&Cancellation> {
        self.entries
            .iter()
            .all(|entry| entry.file > 0 && entry.fact > 0 && usize::from(entry.len) <= max_key)
            .then_some(&self.cancel)
    }

    pub(super) fn replay(
        self,
        mut write: impl FnMut(i64, &str, &str, bool) -> Result<()>,
    ) -> Result<()> {
        for row in self.entries {
            self.cancel.check()?;
            write(
                row.fact.into(),
                &self.kinds[row.kind as usize],
                row.key(&self.text),
                row.found,
            )?;
        }
        Ok(())
    }

    fn sort(&mut self) -> Result<()> {
        let text = &self.text;
        let kinds = &self.kinds;
        let mut indices = [0u8; 16];
        for (i, slot) in indices.iter_mut().enumerate() {
            *slot = i as u8;
        }
        let ordered = &mut indices[..kinds.len()];
        ordered.sort_unstable_by_key(|&i| kinds[i as usize].as_str());
        let mut rank = [0u8; 16];
        for (i, &kind) in ordered.iter().enumerate() {
            rank[kind as usize] = i as u8;
        }
        self.entries.sort_unstable_by_key(|r| rank[r.kind as usize]);
        for group in self.entries.chunk_by_mut(|a, b| a.kind == b.kind) {
            self.cancel.check()?;
            group.sort_unstable_by_key(|r| (r.key(text), r.fact, Reverse(r.start)));
        }
        // Last write wins for both successful and failed lookups.
        self.entries
            .dedup_by(|b, a| a.fact == b.fact && a.kind == b.kind && a.key(text) == b.key(text));
        self.cancel.check()?;
        Ok(())
    }

    pub(super) fn sorted(
        &mut self,
        mut consume: impl FnMut(u32, u32, &str, &str, bool) -> Result<()>,
    ) -> Result<usize> {
        self.sort()?;
        let n = self.entries.len();
        for row in &self.entries {
            consume(
                row.file,
                row.fact,
                &self.kinds[row.kind as usize],
                row.key(&self.text),
                row.found,
            )?;
        }
        self.entries.clear();
        self.kinds.clear();
        self.text.clear();
        Ok(n)
    }

    pub(super) fn worth_parallel(&self) -> bool {
        self.entries.len() >= 4096
    }

    // This step never accesses SQLite and can overlap relationship publication.
    pub(super) fn order(mut self) -> Result<Ordered> {
        let _span = tracing::info_span!("order_dependencies").entered();
        self.cancel.check()?;
        let used = self.entries.capacity() * size_of::<Entry>() + self.text.capacity();
        tracing::info!(
            records = self.entries.len(),
            buffer_bytes = used,
            "initial lookup evidence"
        );
        self.sort()?;
        let text = &self.text;
        // A small offset per unique key lets us finish the numeric sort as
        // well. When the budget is tight, stream keys before reordering.
        let capacity = self.limit.saturating_sub(used) / size_of::<Key>();
        let mut keys = Vec::new();
        let keys = if self.entries.len() <= capacity
            && keys.try_reserve_exact(self.entries.len()).is_ok()
            && keys.capacity() <= capacity
        {
            keys.extend(assign(&mut self.entries, text));
            self.entries
                .sort_unstable_by_key(|r| (r.file, r.start, r.fact));
            Some(keys)
        } else {
            None
        };
        self.cancel.check()?;
        Ok(Ordered { batch: self, keys })
    }
}

struct Key {
    start: u32,
    len: u16,
    kind: u8,
}

pub(super) struct Ordered {
    batch: Initial,
    keys: Option<Vec<Key>>,
}

// Key IDs are dense and follow bytewise (kind, key) order in a fresh
// dictionary. The original offsets are no longer needed by the postings.
fn assign<'a>(entries: &'a mut [Entry], text: &'a str) -> impl Iterator<Item = Key> + 'a {
    entries
        .chunk_by_mut(move |a, b| a.kind == b.kind && a.key(text) == b.key(text))
        .enumerate()
        .map(|(index, group)| {
            let first = &group[0];
            let key = Key {
                start: first.start,
                len: first.len,
                kind: first.kind,
            };
            // Even one entry per key fits in u32 under the 16 MiB limit.
            for row in group {
                row.start = (index + 1) as u32;
            }
            key
        })
}

impl Ordered {
    pub(super) fn publish(self, c: &Connection) -> Result<()> {
        let Initial {
            mut entries,
            text,
            kinds,
            cancel,
            ..
        } = self.batch;
        let lookup = |key: Key| {
            let start = key.start as usize;
            (
                kinds[key.kind as usize].as_str(),
                &text[start..start + key.len as usize],
            )
        };
        if let Some(keys) = self.keys {
            super::super::dictionary::initial::publish(c, keys.into_iter().map(lookup), &cancel)?;
        } else {
            super::super::dictionary::initial::publish(
                c,
                assign(&mut entries, &text).map(lookup),
                &cancel,
            )?;
            entries.sort_unstable_by_key(|r| (r.file, r.start, r.fact));
        }
        drop(text);
        cancel.check()?;
        super::publication::write_pages(
            c,
            entries.into_iter().enumerate().map(|(i, r)| {
                if i.is_multiple_of(1024) {
                    cancel.check()?;
                }
                Ok((r.start.into(), r.file.into(), r.fact.into(), r.found))
            }),
        )?;
        cancel.check()
    }
}

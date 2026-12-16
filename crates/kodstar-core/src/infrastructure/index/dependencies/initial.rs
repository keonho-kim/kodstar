// Purpose: 최초 분석의 조회 근거를 제한된 버퍼에서 정렬해 사전과 페이지에 전달.
// Pattern: Bounded Batch.
// Usage: 해석 저널이 입력 순서로 추가하며 초과 시 기존 SQL 저널로 전부 이관.
// Related: crates/kodstar-core/src/infrastructure/index/dependencies/journal.rs, crates/kodstar-core/src/infrastructure/index/dependencies/publication.rs.

use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use rusqlite::Connection;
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
    kinds: Vec<smol_str::SmolStr>,
    limit: usize,
    cancel: Cancellation,
}

impl Initial {
    pub(super) fn new(c: &Connection, limit: usize, cancel: &Cancellation) -> Result<Option<Self>> {
        if c.is_autocommit() || limit < 1 << 20 {
            return Ok(None);
        }
        // Other languages can consult in-flight evidence during resolution.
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
        Ok(eligible.then(|| Self {
            entries: Vec::new(),
            text: String::new(),
            kinds: Vec::with_capacity(16),
            limit: limit.saturating_sub(16 * size_of::<smol_str::SmolStr>()),
            cancel: cancel.clone(),
        }))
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

    pub(super) fn publish(mut self, c: &Connection) -> Result<()> {
        self.cancel.check()?;
        let text = &self.text;
        let kinds = &self.kinds;
        tracing::info!(
            records = self.entries.len(),
            buffer_bytes = self.entries.capacity() * size_of::<Entry>() + self.text.capacity(),
            "initial lookup evidence"
        );
        // Group by the small set of kinds first. Text keys only need comparing
        // within a kind; the dictionary consumes the groups in lexical order.
        self.entries
            .sort_unstable_by_key(|r| kinds[r.kind as usize].as_str());
        for group in self.entries.chunk_by_mut(|a, b| a.kind == b.kind) {
            self.cancel.check()?;
            group.sort_unstable_by_key(|r| (r.key(text), r.fact, Reverse(r.start)));
        }
        // The last lookup for one fact wins, just as in INSERT OR REPLACE.
        self.entries
            .dedup_by(|b, a| a.fact == b.fact && a.kind == b.kind && a.key(text) == b.key(text));
        let mut keys = super::super::dictionary::SortedKeys::new(c)?;
        for group in self
            .entries
            .chunk_by_mut(|a, b| a.kind == b.kind && a.key(text) == b.key(text))
        {
            self.cancel.check()?;
            let first = &group[0];
            let id = keys.intern(&kinds[first.kind as usize], first.key(text))?;
            let id = u32::try_from(id).map_err(|_| rusqlite::Error::InvalidQuery)?;
            // No more text comparisons. Reuse the offset for the dense dictionary ID.
            for row in group {
                row.start = id;
            }
        }
        keys.finish()?;
        drop(self.text);
        self.entries
            .sort_unstable_by_key(|r| (r.file, r.start, r.fact));
        self.cancel.check()?;
        super::publication::write_pages(
            c,
            self.entries
                .into_iter()
                .map(|r| Ok((r.start.into(), r.file.into(), r.fact.into(), r.found))),
        )?;
        Ok(())
    }
}

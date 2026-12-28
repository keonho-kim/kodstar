// Purpose: 정수 ID 집합을 분포에 맞는 정렬 배열 또는 비트맵으로 저장한다.
// Pattern: Adaptive Set.
// Usage: 헤더 도달 행과 부분 구문 심볼의 포함 판정, 매크로 이름의 순번 조회에 사용한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/reach.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/macros/directives.rs.

use super::budget::Budget;
use crate::domain::diagnostics::Result;
use rusqlite::Connection;

pub(super) enum Keys {
    Sparse(Vec<i64>),
    Dense {
        base: i64,
        words: Vec<u64>,
        ranks: Vec<u32>,
    },
}

impl Keys {
    // Only static projections of unique integer IDs from this snapshot.
    pub(super) fn load(
        c: &Connection,
        budget: &mut Budget<'_>,
        query: &'static str,
    ) -> Result<Option<Self>> {
        budget.cancel.check()?;
        let bounds =
            format!("SELECT coalesce(min(id),0),coalesce(max(id),0),count(*) FROM ({query})");
        let (lo, hi, count) =
            c.query_row(&bounds, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let Some(mut ids) = Self::new(budget, lo, hi, count, false) else {
            return Ok(None);
        };
        let mut q = c.prepare(&format!("{query} ORDER BY id"))?;
        for (i, id) in q.query_map([], |r| r.get(0))?.enumerate() {
            if i.is_multiple_of(1024) {
                budget.cancel.check()?;
            }
            ids.push(id?, i);
        }
        Ok(Some(ids))
    }

    pub(super) fn new(
        budget: &mut Budget<'_>,
        first: i64,
        last: i64,
        count: usize,
        ranked: bool,
    ) -> Option<Self> {
        let span = usize::try_from(last.checked_sub(first)?).ok()?;
        let n = span / 64 + 1;
        let cost = size_of::<u64>() + if ranked { size_of::<u32>() } else { 0 };
        if n.saturating_mul(cost) >= count.saturating_mul(size_of::<i64>())
            || count > u32::MAX as usize
        {
            return budget.vector(count).map(Self::Sparse);
        }
        let mut words = budget.vector(n)?;
        words.resize(n, 0);
        let mut ranks = budget.vector(if ranked { n } else { 0 })?;
        if ranked {
            ranks.resize(n, 0)
        }
        Some(Self::Dense {
            base: first,
            words,
            ranks,
        })
    }

    // Input is unique and sorted. The running ordinal minus the earlier
    // bits in this word is the prefix rank, even after a long empty gap.
    pub(super) fn push(&mut self, id: i64, ordinal: usize) {
        match self {
            Self::Sparse(ids) => ids.push(id),
            Self::Dense { base, words, ranks } => {
                let offset = (id - *base) as usize;
                let word = &mut words[offset / 64];
                if let Some(rank) = ranks.get_mut(offset / 64) {
                    *rank = ordinal as u32 - word.count_ones()
                }
                *word |= 1u64 << (offset % 64);
            }
        }
    }

    pub(super) fn index(&self, id: i64) -> Option<usize> {
        match self {
            Self::Sparse(ids) => ids.binary_search(&id).ok(),
            Self::Dense { base, words, ranks } => {
                let offset = usize::try_from(id.checked_sub(*base)?).ok()?;
                let word = *words.get(offset / 64)?;
                let bit = 1u64 << (offset % 64);
                if word & bit == 0 {
                    return None;
                }
                let rank = ranks.get(offset / 64)?;
                Some((*rank + (word & (bit - 1)).count_ones()) as usize)
            }
        }
    }
    pub(super) fn contains(&self, id: i64) -> bool {
        match self {
            Self::Sparse(ids) => ids.binary_search(&id).is_ok(),
            Self::Dense { base, words, .. } => {
                let offset = id.wrapping_sub(*base) as usize;
                words
                    .get(offset / 64)
                    .is_some_and(|word| word & (1u64 << (offset % 64)) != 0)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn membership_and_ordinals_match_across_word_boundaries_and_large_gaps() {
        let cancel = crate::Cancellation::default();
        for last in [201, i64::MAX] {
            let ids = [3, 4, 65, 66, 67, 68, 133, 199, last];
            let mut budget = Budget {
                remaining: 512,
                cancel: &cancel,
            };
            let mut keys = Keys::new(&mut budget, ids[0], last, ids.len(), true).unwrap();
            for (i, &id) in ids.iter().enumerate() {
                keys.push(id, i);
            }
            for id in (0..210).chain([i64::MAX - 1, i64::MAX]) {
                assert_eq!(keys.index(id), ids.binary_search(&id).ok());
                assert_eq!(keys.contains(id), ids.contains(&id));
            }
        }
    }
}

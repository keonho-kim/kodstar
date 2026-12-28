// Purpose: 구문이 성립한 투영이 모든 도달 가능한 코드 영역을 실제로 포함했는지 확인.
// Pattern: Coverage Ledger.
// Usage: parser가 투영 추출 전에 필요 영역을 확인하고 성공한 tree만 기록.
// Related: crates/kodstar-core/src/infrastructure/parse/conditional/mod.rs.

use super::Plan;
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::Result;

pub(in crate::infrastructure::parse) struct Coverage {
    remaining: Vec<u64>,
}

impl Plan {
    pub(in crate::infrastructure::parse) fn coverage(
        &self,
        cancel: &Cancellation,
    ) -> Result<Coverage> {
        let mut remaining = vec![0u64; self.regions.len().div_ceil(64)];
        for (index, region) in self.regions.iter().enumerate() {
            if region.has_code && region.guard.witness(cancel)?.is_some() {
                remaining[index / 64] |= 1 << (index % 64);
            }
        }
        Ok(Coverage { remaining })
    }
}

impl Coverage {
    pub(in crate::infrastructure::parse) fn complete(&self) -> bool {
        self.remaining.iter().all(|&word| word == 0)
    }

    pub(in crate::infrastructure::parse) fn first_uncovered(
        &self,
        plan: &Plan,
    ) -> Option<std::ops::Range<usize>> {
        let (index, word) = self
            .remaining
            .iter()
            .enumerate()
            .find(|&(_, word)| *word != 0)?;
        Some(
            plan.regions[index * 64 + word.trailing_zeros() as usize]
                .range
                .clone(),
        )
    }

    pub(super) fn needs(&self, active: &[u64]) -> bool {
        self.remaining
            .iter()
            .zip(active)
            .any(|(needed, visible)| needed & visible != 0)
    }

    pub(in crate::infrastructure::parse) fn record(&mut self, active: &[u64]) {
        for (needed, visible) in self.remaining.iter_mut().zip(active) {
            *needed &= !visible;
        }
    }
}

pub(super) fn has_code(source: &[u8], native: bool) -> bool {
    let mut at = 0;
    while at < source.len() {
        if source[at].is_ascii_whitespace() {
            at += 1;
            continue;
        }
        let rest = &source[at..];
        // A diagnostic-only alternative has no declaration or use to
        // recover. Keep testing every surrounding region, including the
        // unfinished declaration if no alternative can complete it.
        if native
            && let Some(body) = rest.strip_prefix(b"#")
            && body
                .trim_ascii_start()
                .strip_prefix(b"error")
                .is_some_and(|end| end.is_empty() || end[0].is_ascii_whitespace())
        {
            at += memchr::memchr(b'\n', rest).unwrap_or(rest.len());
            continue;
        }
        if rest.starts_with(b"//") {
            at += memchr::memchr(b'\n', rest).unwrap_or(rest.len());
            continue;
        }
        let (width, close): (usize, &[u8]) = if rest.starts_with(b"/*") {
            (2, b"*/")
        } else {
            return true;
        };
        let Some(length) = memchr::memmem::find(&rest[width..], close) else {
            return true; // Unterminated trivia must still reach syntax validation.
        };
        at += width + length + close.len();
    }
    false
}

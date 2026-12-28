// Purpose: 분석 세대별 이름·심볼 인덱스의 할당량과 취소 확인을 한곳에서 관리한다.
// Pattern: Resource Budget.
// Usage: 전체 해석에서 공통 인덱스와 Rust 전용 인덱스가 예약 가능한 배열만 만든다.
// Related: crates/kodstar-core/src/application/analysis/resolve/catalog.rs, crates/kodstar-core/src/application/analysis/resolve/rust/index.rs.

use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use rusqlite::{Connection, Row};

pub(super) struct Budget<'a> {
    pub(super) remaining: usize,
    pub(super) cancel: &'a Cancellation,
}

impl Budget<'_> {
    pub(super) fn vector<T>(&mut self, capacity: usize) -> Option<Vec<T>> {
        let mut values = Vec::new();
        if capacity > self.remaining / size_of::<T>() {
            return None;
        }
        values.try_reserve_exact(capacity).ok()?;
        self.remaining = self
            .remaining
            .checked_sub(values.capacity() * size_of::<T>())?;
        Some(values)
    }

    // Grow in small chunks. A failed allocation abandons the entire snapshot,
    // never publishing absence from a partial table.
    pub(super) fn read<T>(
        &mut self,
        c: &Connection,
        query: &str,
        text: &[usize],
        decode: impl Fn(&Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Option<Vec<T>>> {
        self.cancel.check()?;
        let mut stmt = c.prepare(query)?;
        let mut rows = stmt.query([])?;
        let mut values = Vec::new();
        while let Some(row) = rows.next()? {
            if values.len() == values.capacity() {
                self.cancel.check()?;
                let count = (self.remaining / size_of::<T>()).min(256);
                if count == 0 || values.try_reserve_exact(count).is_err() {
                    return Ok(None);
                }
                let required = (values.capacity() - values.len()).saturating_mul(size_of::<T>());
                let Some(rest) = self.remaining.checked_sub(required) else {
                    return Ok(None);
                };
                self.remaining = rest;
            }
            for &i in text {
                let n = row
                    .get_ref(i)?
                    .as_str_or_null()
                    .map_err(rusqlite::Error::from)?
                    .map_or(0, str::len);
                let Some(rest) = self.remaining.checked_sub(n) else {
                    return Ok(None);
                };
                self.remaining = rest;
            }
            values.push(decode(row)?);
        }
        Ok(Some(values))
    }
}

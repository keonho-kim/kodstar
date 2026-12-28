// Purpose: 한 작업자가 현재 파일의 같은 지시문 구간을 재조회할 때 탐색 결과를 재사용한다.
// Pattern: Bounded Memoization.
// Usage: 호출·인자·전달 해석이 같은 위치의 전처리기 상태를 읽는다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/macros/directives.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/macros/visibility.rs.

use super::{
    Lookup,
    visibility::{self, Target, Visible},
};
use crate::domain::diagnostics::Result;

const SLOTS: usize = 128;
const MAX_TARGETS: usize = 8;

#[derive(Default)]
pub(in crate::application::analysis::resolve) struct Memo {
    window: Option<(i64, usize)>,
    entries: Vec<(i64, Visible)>,
}

impl Memo {
    pub(in crate::application::analysis::resolve) const BYTES: usize =
        SLOTS * (size_of::<(i64, Visible)>() + MAX_TARGETS * size_of::<Target>());
    fn find(&mut self, file: i64, cutoff: usize, key: i64) -> Option<Visible> {
        if self.window != Some((file, cutoff)) {
            self.entries.clear();
            self.window = Some((file, cutoff));
            return None;
        }
        let i = self.entries.binary_search_by_key(&key, |e| e.0).ok()?;
        Some(self.entries[i].1.clone())
    }
    fn insert(&mut self, key: i64, found: &Visible) {
        if found.incomplete || found.targets.len() > MAX_TARGETS || self.entries.len() >= SLOTS {
            return;
        }
        if self.entries.capacity() == 0 && self.entries.try_reserve_exact(SLOTS).is_err() {
            return;
        }
        let i = self.entries.partition_point(|entry| entry.0 < key);
        self.entries.insert(i, (key, found.clone()));
    }
}

impl Lookup<'_, '_> {
    pub(super) fn macro_at(&self, key: i64, position: usize) -> Result<Visible> {
        let index = self.prepared.directives.as_deref();
        let file = self.origin_file;
        if let Some(data) = index
            && let Some(hit) = self.prepared.macro_memo.borrow_mut().find(
                file,
                data.cutoff(file, position as i64),
                key,
            )
        {
            return Ok(hit);
        }
        let result = visibility::visible(self.connection, index, file, key, position, None)?;
        if index.is_some() {
            self.prepared.macro_memo.borrow_mut().insert(key, &result);
        }
        Ok(result)
    }
}

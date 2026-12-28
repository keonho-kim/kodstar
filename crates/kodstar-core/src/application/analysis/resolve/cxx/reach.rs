// Purpose: 헤더별로 도달 대상의 밀도에 맞춰 행을 압축한다.
// Pattern: Adaptive Adjacency Index.
// Usage: 전역 C/C++ 이름 해석에서 파일 간 도달 여부를 확인한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/sets.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/providers.rs.

use crate::application::analysis::resolve::{budget::Budget, sets::Keys};
use crate::domain::diagnostics::{Error, Result};
use rusqlite::Connection;

pub(super) struct Reach(Vec<(i64, Keys)>);
impl Reach {
    pub(super) fn load(c: &Connection, budget: &mut Budget<'_>) -> Result<Option<Self>> {
        let mut roots=c.prepare("SELECT source,min(target),max(target),count(*) FROM cxx_paths GROUP BY source ORDER BY source")?;
        let mut rows = roots.query([])?;
        let mut pairs = c.prepare("SELECT source,target FROM cxx_paths ORDER BY source,target")?;
        let mut edges = pairs.query([])?;
        let count = c.query_row("SELECT count(DISTINCT source) FROM cxx_paths", [], |r| {
            r.get(0)
        })?;
        let Some(mut result) = budget.vector(count) else {
            return Ok(None);
        };
        while let Some(r) = rows.next()? {
            budget.cancel.check()?;
            let root = r.get(0)?;
            let len = r.get(3)?;
            let Some(mut set) = Keys::new(budget, r.get(1)?, r.get(2)?, len, false) else {
                return Ok(None);
            };
            for i in 0..len {
                if i.is_multiple_of(1024) {
                    budget.cancel.check()?
                }
                let pair = edges
                    .next()?
                    .ok_or_else(|| Error::operation("incomplete header closure"))?;
                if pair.get::<_, i64>(0)? != root {
                    return Err(Error::operation("unexpected header source"));
                }
                set.push(pair.get(1)?, i);
            }
            result.push((root, set));
        }
        Ok(Some(Self(result)))
    }
    pub(super) fn contains(&self, root: i64, file: i64) -> bool {
        root == file
            || self
                .0
                .binary_search_by_key(&root, |pair| pair.0)
                .is_ok_and(|i| self.0[i].1.contains(file))
    }
}

// Purpose: Rust impl 선언 순서에 따라 소유자를 반영하고 최종 변경만 일괄 기록.
// Pattern: Bounded Batch.
// Usage: owners가 선택한 타입을 다음 힌트와 이후 멤버 조회에 즉시 노출한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/owners.rs, crates/kodstar-core/src/application/analysis/resolve/rust/index.rs.

use super::Index;
use crate::application::analysis::resolve::rust::work::fallback;
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use rusqlite::{Connection, params_from_iter};

impl Index {
    pub(in crate::application::analysis::resolve) fn assign_owner(
        &mut self,
        method: i64,
        owner: i64,
    ) -> Result<()> {
        let at = self
            .symbols
            .binary_search_by_key(&method, |s| s.id)
            .map_err(|_| fallback())?;
        let s = &mut self.symbols[at];
        let prev = s.owner.ok_or_else(fallback)?;
        if prev == owner {
            return Ok(());
        }
        let key = s.name_key;
        let prior = self
            .members
            .binary_search_by_key(&(prev, key, method), |m| (m.owner, m.key, m.id))
            .map_err(|_| Error::operation("owner hint is absent from the member index"))?;
        let mut member = self.members.remove(prior);
        member.owner = owner;
        let next = self
            .members
            .partition_point(|m| (m.owner, m.key, m.id) < (owner, key, method));
        self.members.insert(next, member);
        s.owner = Some(owner);
        s.changed_owner = true;
        Ok(())
    }

    pub(in crate::application::analysis::resolve) fn write_owners(
        &self,
        c: &Connection,
        cancel: &Cancellation,
    ) -> Result<()> {
        const ROWS: usize = 64;
        let tuples = ["(?,?)"; ROWS].join(",");
        let mut statement = c.prepare(&format!(
            "WITH batch(id,owner) AS (VALUES {tuples})
             UPDATE symbols_rows SET owner_id=b.owner FROM batch b
             WHERE symbols_rows.id=b.id AND b.id IS NOT NULL"
        ))?;
        let mut changed = self.symbols.iter().filter(|s| s.changed_owner);
        loop {
            cancel.check()?;
            let mut values = [None; 2 * ROWS];
            let mut count = 0;
            for (i, s) in changed.by_ref().take(ROWS).enumerate() {
                values[2 * i] = Some(s.id);
                values[2 * i + 1] = s.owner;
                count += 1;
            }
            if count == 0 {
                break;
            }
            if statement.execute(params_from_iter(values))? != count {
                return Err(Error::operation(
                    "missing symbol while publishing Rust owners",
                ));
            }
        }
        Ok(())
    }
}

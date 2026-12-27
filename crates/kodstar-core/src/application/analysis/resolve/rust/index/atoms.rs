// Purpose: Rust 전체 분석 중 반복되는 바인딩·구문 문자열 조회를 한 세대에 한정.
// Pattern: Bounded Snapshot.
// Usage: Rust 인덱스가 소유하며 저장소가 희소하거나 너무 크면 SQL 조인으로 돌아간다.
// Related: crates/kodstar-core/src/application/analysis/resolve/rust/index.rs, crates/kodstar-core/src/application/analysis/resolve/facts.rs, crates/kodstar-core/src/application/analysis/resolve/scopes.rs.

use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::Result;
use rusqlite::{Connection, Error};
use std::ops::Range;

// A gap and an interned empty string must not compare equal.
type Slot = Option<Range<u32>>;

pub(in crate::application::analysis::resolve) struct Atoms {
    slots: Vec<Slot>,
    text: String,
}

impl Atoms {
    pub(super) fn load(
        c: &Connection,
        limit: usize,
        cancel: &Cancellation,
    ) -> Result<Option<Self>> {
        cancel.check()?;
        let limit = limit.min(4 << 20);
        let last: i64 = c.query_row("SELECT coalesce(max(id),0) FROM atoms", [], |r| r.get(0))?;
        let Ok(count) = usize::try_from(last) else {
            return Ok(None);
        };
        let mut slots = Vec::new();
        if count == 0
            || count > limit / size_of::<Slot>()
            || slots.try_reserve_exact(count).is_err()
        {
            return Ok(None);
        }
        let Some(remaining) = limit.checked_sub(slots.capacity() * size_of::<Slot>()) else {
            return Ok(None);
        };
        slots.resize(count, None);
        let mut text = String::new();
        let mut query = c.prepare("SELECT id,value FROM atoms ORDER BY id")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            cancel.check()?;
            let id: i64 = row.get(0)?;
            if id <= 0 || id > last {
                return Ok(None);
            }
            let value = row.get_ref(1)?.as_str().map_err(Error::from)?;
            let start = text.len();
            if value.len() > remaining - start {
                return Ok(None);
            }
            if start + value.len() > text.capacity() {
                let growth = value.len().max(64 * 1024).min(remaining - start);
                if text.try_reserve_exact(growth).is_err() || text.capacity() > remaining {
                    return Ok(None);
                }
            }
            text.push_str(value);
            slots[id as usize - 1] = Some(start as u32..text.len() as u32);
        }
        Ok(Some(Self { slots, text }))
    }

    pub(in crate::application::analysis::resolve) fn bytes(&self) -> usize {
        self.slots.capacity() * size_of::<Slot>() + self.text.capacity()
    }

    pub(in crate::application::analysis::resolve) fn get(&self, id: i64) -> rusqlite::Result<&str> {
        let span = usize::try_from(id)
            .ok()
            .and_then(|id| id.checked_sub(1))
            .and_then(|slot| self.slots.get(slot))
            .and_then(Option::as_ref)
            .ok_or_else(|| Error::ModuleError("missing Rust analysis atom".into()))?;
        Ok(&self.text[span.start as usize..span.end as usize])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_ids_never_alias_empty_text_and_excessive_ranges_use_sql() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE atoms(id INTEGER PRIMARY KEY,value TEXT NOT NULL);
             INSERT INTO atoms VALUES(1,''),(3,'호출'),(5,'target');",
        )?;
        let cancel = Cancellation::default();
        let atoms = Atoms::load(&db, 1024, &cancel)?.ok_or(Error::InvalidQuery)?;
        assert_eq!(atoms.get(1)?, "");
        assert_eq!(atoms.get(3)?, "호출");
        assert_eq!(atoms.get(5)?, "target");
        for missing in [-1, 0, 2, 4, 6] {
            assert!(atoms.get(missing).is_err());
        }
        db.execute("INSERT INTO atoms VALUES(?1,'last')", [i64::MAX])?;
        assert!(Atoms::load(&db, 1024, &cancel)?.is_none());
        Ok(())
    }
}

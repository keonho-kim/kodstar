// Purpose: 사실 writer 수명 안에서 작은 문자열 ID를 제한적으로 재사용.
// Pattern: Direct-Mapped Cache.
// Usage: FactWriter가 transaction의 추출 단계 동안만 소유하고 rollback 전에 해제.
// Related: crates/kodstar-core/src/infrastructure/index/facts.rs, crates/kodstar-core/src/infrastructure/index/atoms/mod.rs.

use crate::domain::{languages::Language, relations::RelationKind};
use rusqlite::{Connection, Result, Statement};
use smol_str::SmolStr;
use std::hash::{DefaultHasher, Hash, Hasher};

type Slot = Option<(SmolStr, i64)>;

pub(crate) struct Writer<'a> {
    connection: &'a Connection,
    find: Statement<'a>,
    insert: Statement<'a>,
    slots: Box<[Slot]>,
    languages: [Option<i64>; Language::ALL.len()],
    relations: [Option<i64>; RelationKind::ALL.len()],
}

impl<'a> Writer<'a> {
    pub(crate) fn new(c: &'a Connection) -> Result<Self> {
        let limit =
            (c.limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH)? as usize / 32).min(65536);
        Ok(Self {
            connection: c,
            find: c.prepare("SELECT id FROM atoms WHERE value=?1")?,
            insert: c
                .prepare("INSERT INTO atoms(value) VALUES(?1) ON CONFLICT(value) DO NOTHING")?,
            languages: [None; Language::ALL.len()],
            relations: [None; RelationKind::ALL.len()],
            slots: vec![None; limit / size_of::<Slot>()].into_boxed_slice(),
        })
    }

    // Only inline strings are retained, so every slot has a fixed byte cost.
    // A collision displaces one key and never substitutes a different ID.
    fn slot(&self, value: &str) -> Option<usize> {
        if self.slots.is_empty() || value.len() > SmolStr::INLINE_CAP {
            return None;
        }
        let mut hash = DefaultHasher::new();
        value.hash(&mut hash);
        Some(hash.finish() as usize % self.slots.len())
    }

    pub(crate) fn intern(&mut self, value: &str) -> Result<i64> {
        let slot = self.slot(value);
        if let Some(i) = slot
            && let Some((key, id)) = &self.slots[i]
            && key == value
        {
            return Ok(*id);
        }
        let inserted = self.insert.execute([value]);
        self.insert.clear_bindings();
        let id = if inserted? == 1 {
            self.connection.last_insert_rowid()
        } else {
            let found = self.find.query_row([value], |r| r.get(0));
            self.find.clear_bindings();
            found?
        };
        if let Some(i) = slot {
            self.slots[i] = Some((SmolStr::new_inline(value), id));
        }
        Ok(id)
    }
    // Discriminants are process-local slots only. Assign persistent atom IDs
    // lazily on first use so insertion order is identical to the string path.
    pub(crate) fn language(&mut self, language: Language) -> Result<i64> {
        if let Some(id) = self.languages[language as usize] {
            return Ok(id);
        }
        let id = self.intern(language.as_str())?;
        self.languages[language as usize] = Some(id);
        Ok(id)
    }

    pub(crate) fn relation(&mut self, relation: RelationKind) -> Result<i64> {
        if let Some(id) = self.relations[relation as usize] {
            return Ok(id);
        }
        let id = self.intern(relation.as_str())?;
        self.relations[relation as usize] = Some(id);
        Ok(id)
    }

    pub(crate) fn optional(&mut self, value: Option<&str>) -> Result<Option<i64>> {
        value.map(|v| self.intern(v)).transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn colliding_names_keep_their_exact_ids_without_rewriting_atoms() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(super::super::SCHEMA)?;
        // Limit the available space so even the shortest distinct names collide.
        c.set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH, 1024)?;
        let mut writer = Writer::new(&c)?;
        let names = ["", "shared", "Shared", "함수", "shared::member"];
        let ids = names
            .iter()
            .map(|name| writer.intern(name))
            .collect::<Result<Vec<_>>>()?;
        let writes = c.total_changes();
        assert_eq!(writes, names.len() as u64);
        for (name, id) in names.into_iter().zip(ids) {
            assert_eq!(writer.intern(name)?, id);
            assert_eq!(writer.intern(name)?, id);
        }
        assert_eq!(c.total_changes(), writes);
        Ok(())
    }
    #[test]
    fn a_large_value_is_not_retained_by_cache_or_bindings() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(super::super::SCHEMA)?;
        let mut writer = Writer::new(&c)?;
        let before = writer.insert.get_status(rusqlite::StatementStatus::MemUsed);
        writer.intern(&"x".repeat(300000))?;
        assert!(writer.slots.iter().all(Option::is_none));
        assert!(writer.insert.get_status(rusqlite::StatementStatus::MemUsed) < before + 4096);
        Ok(())
    }
}

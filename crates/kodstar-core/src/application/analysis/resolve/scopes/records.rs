// Purpose: 파일 내부의 이름 인덱스와 바인딩 속성·문자열 저장소를 분리한다.
// Pattern: Indexed Storage.
// Usage: Lexical이 한 파일 또는 Rust 전체 입력을 읽을 때 같은 저장 방식을 사용한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/scopes.rs, crates/kodstar-core/src/application/analysis/resolve/scopes/selection.rs.

use super::{Atoms, Binding, Budget, Lexical};
use crate::domain::diagnostics::Result;
use rusqlite::Row;

#[derive(Clone, Copy)]
pub(super) struct Text {
    start: u32,
    end: u32,
}

impl Text {
    fn push(pool: &mut String, value: &str) -> Self {
        let start = pool.len() as u32;
        pool.push_str(value);
        Self {
            start,
            end: pool.len() as u32,
        }
    }

    pub(super) fn get(self, pool: &str) -> &str {
        // Both offsets come from complete UTF-8 appends, never from database offsets.
        &pool[self.start as usize..self.end as usize]
    }
}

// Only this small array moves during sorting and scope/name searches.
pub(super) struct Entry {
    pub scope: u32,
    pub key: Text,
    pub slot: u32,
}

pub(super) struct Record {
    pub id: i64,
    pub position: usize,
    pub target: Option<u32>,
    pub kind: Text,
    pub namespace: Text,
    pub module: Option<Text>,
    pub imported: Option<Text>,
    type_name: Option<Text>,
    pub import: bool,
}

impl Record {
    pub(super) fn binding(&self, scope: u32, text: &str) -> Binding {
        let owned = |value: Text| value.get(text).to_owned();
        Binding {
            scope,
            target: self.target,
            module: self.module.map(owned),
            imported: self.imported.map(owned),
            type_name: self.type_name.map(owned),
            kind: owned(self.kind),
            position: self.position,
        }
    }
}

impl Lexical {
    pub(super) fn row(&self, entry: &Entry) -> &Record {
        &self.records[entry.slot as usize]
    }

    pub(super) fn reserve_names(&mut self, names: usize, budget: &mut Budget) -> bool {
        names <= u32::MAX as usize
            && budget.reserve(&mut self.entries, names)
            && budget.reserve(&mut self.records, names)
    }

    fn reserve_text(&mut self, extra: usize, budget: &mut Budget) -> bool {
        let before = self.text.capacity();
        let needed = self.text.len().saturating_add(extra);
        if needed > u32::MAX as usize {
            return false;
        }
        if needed <= before {
            return true;
        }
        let growth = before.clamp(128, 4096).min(budget.0).max(needed - before);
        if growth > budget.0
            || self
                .text
                .try_reserve_exact(before - self.text.len() + growth)
                .is_err()
        {
            return false;
        }
        budget.take(self.text.capacity() - before)
    }

    pub(super) fn push(
        &mut self,
        row: &Row<'_>,
        budget: &mut Budget,
        atoms: Option<&Atoms>,
    ) -> Result<bool> {
        let read = |i: usize| -> rusqlite::Result<Option<&str>> {
            match atoms {
                Some(table) => row
                    .get::<_, Option<i64>>(i)?
                    .map(|id| table.get(id))
                    .transpose(),
                None => Ok(row.get_ref(i)?.as_str_or_null()?),
            }
        };
        let key = read(1)?.ok_or(rusqlite::Error::InvalidQuery)?;
        let namespace = read(2)?.ok_or(rusqlite::Error::InvalidQuery)?;
        let module = read(4)?;
        let imported = read(5)?;
        let type_name = read(6)?;
        let kind = read(7)?.ok_or(rusqlite::Error::InvalidQuery)?;
        let bytes = [
            Some(key),
            Some(namespace),
            module,
            imported,
            type_name,
            Some(kind),
        ]
        .into_iter()
        .flatten()
        .map(str::len)
        .sum();
        if !self.reserve_text(bytes, budget) {
            return Ok(false);
        }
        let wildcard = row.get::<_, bool>(9)? && matches!(kind, "import" | "export" | "include");
        let import = module.is_some() && (wildcard || kind == "go_import");
        self.has_python_directives |= matches!(kind, "python_global" | "python_nonlocal");
        self.entries.push(Entry {
            scope: row.get(0)?,
            key: Text::push(&mut self.text, key),
            slot: self.records.len() as u32,
        });
        let mut store = |value: &str| Text::push(&mut self.text, value);
        self.records.push(Record {
            id: row.get(11)?,
            position: row.get(8)?,
            target: row.get(3)?,
            kind: store(kind),
            namespace: store(namespace),
            module: module.map(&mut store),
            imported: imported.map(&mut store),
            type_name: type_name.map(store),
            import,
        });
        Ok(true)
    }
}

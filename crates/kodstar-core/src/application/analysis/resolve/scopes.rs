// Purpose: 파일별 바인딩·상위 범위·와일드카드 선언을 예산 안에서 준비.
// Pattern: Bounded File Snapshot.
// Usage: 식별자 해석에서 한 파일씩 읽고 Rust 전체 해석은 같은 레코드를 일괄 로드.
// Related: crates/kodstar-core/src/application/analysis/resolve/scopes/bulk.rs, crates/kodstar-core/src/application/analysis/resolve/scopes/selection.rs.

mod bulk;
mod selection;

use super::rust::index::atoms::Atoms;
use super::{Binding, FileContext};
use crate::domain::diagnostics::Result;
use crate::infrastructure::index::cached::Sql;
use rusqlite::Row;
use smol_str::SmolStr;

struct Entry {
    id: i64,
    key: SmolStr,
    namespace: SmolStr,
    binding: Binding,
    wildcard: bool,
}

struct Scope {
    id: u32,
    parent: Option<u32>,
    ruby_barrier: bool,
}

#[derive(Default)]
pub(super) struct Lexical {
    file: Option<i64>,
    entries: Vec<Entry>,
    parents: Vec<Scope>,
    symbols: Vec<(u32, i64)>,
    stars: Vec<(i64, usize)>,
}

pub(super) struct Scopes {
    files: Vec<(FileContext, Lexical)>,
    paths: Vec<usize>,
    pub(super) bytes: usize,
}

const BINDINGS: &str = "SELECT b.scope_id,n.value,ns.value,b.target_local,m.value,i.value,
        t.value,k.value,b.start_byte,b.name IS (SELECT id FROM atoms WHERE value='*'),b.file_id,b.id
    FROM bindings_rows b
    LEFT JOIN atoms n ON n.id=b.name_key
    LEFT JOIN atoms ns ON ns.id=b.namespace
    LEFT JOIN atoms m ON m.id=b.module_name
    LEFT JOIN atoms i ON i.id=b.imported_name
    LEFT JOIN atoms t ON t.id=b.type_name
    LEFT JOIN atoms k ON k.id=b.kind";

const ORDER: &str = "ORDER BY b.file_id,b.scope_id,n.value,b.start_byte DESC,b.id DESC";

struct Budget(usize);

impl Budget {
    fn reserve<T>(&mut self, items: &mut Vec<T>, count: usize) -> bool {
        let prior = items.capacity();
        if count > self.0 / size_of::<T>() || items.try_reserve_exact(count).is_err() {
            return false;
        }
        self.take((items.capacity() - prior) * size_of::<T>())
    }

    fn take(&mut self, bytes: usize) -> bool {
        let Some(rest) = self.0.checked_sub(bytes) else {
            return false;
        };
        self.0 = rest;
        true
    }
}

impl Lexical {
    fn new(file: i64, names: usize, scopes: usize, budget: &mut Budget) -> Option<Self> {
        let mut data = Self {
            file: Some(file),
            ..Self::default()
        };
        if !budget.reserve(&mut data.entries, names) || !budget.reserve(&mut data.parents, scopes) {
            return None;
        }
        Some(data)
    }

    fn push(&mut self, row: &Row<'_>, budget: &mut Budget, atoms: Option<&Atoms>) -> Result<bool> {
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
        // Short keys live in Entry. Longer SmolStr values can own an
        // Arc<str>, including two reference counters and trailing padding.
        for value in [key, namespace] {
            if value.len() > SmolStr::INLINE_CAP
                && !budget.take(
                    (value.len() + 2 * size_of::<usize>())
                        .next_multiple_of(std::mem::align_of::<usize>()),
                )
            {
                return Ok(false);
            }
        }
        for text in [module, imported, type_name, Some(kind)]
            .into_iter()
            .flatten()
        {
            if !budget.take(text.len()) {
                return Ok(false);
            }
        }
        let binding = Binding {
            scope: row.get(0)?,
            target: row.get(3)?,
            module: module.map(str::to_owned),
            imported: imported.map(str::to_owned),
            type_name: type_name.map(str::to_owned),
            kind: kind.to_owned(),
            position: row.get(8)?,
        };
        let wildcard = row.get::<_, bool>(9)?
            && binding.module.is_some()
            && matches!(binding.kind.as_str(), "import" | "export" | "include");
        self.entries.push(Entry {
            id: row.get(11)?,
            key: key.into(),
            namespace: namespace.into(),
            binding,
            wildcard,
        });
        Ok(true)
    }

    pub(super) fn load(&mut self, c: &Sql<'_>, file: i64, limit: usize) -> Result<()> {
        *self = Self::default();
        if limit == 0 {
            return Ok(());
        }
        let (names, scopes, symbols) = c.cached_row(
            "SELECT (SELECT count(*) FROM bindings_rows WHERE file_id=?1),
                    (SELECT count(*) FROM scopes WHERE file_id=?1),
                    (SELECT count(*) FROM symbols_rows WHERE file_id=?1)",
            [file],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let mut budget = Budget(limit);
        let Some(mut data) = Self::new(file, names, scopes, &mut budget) else {
            return Ok(());
        };
        let mut select = c.cached_prepare(&format!("{BINDINGS} WHERE b.file_id=?1 {ORDER}"))?;
        let mut rows = select.query([file])?;
        while let Some(row) = rows.next()? {
            if !data.push(row, &mut budget, None)? {
                return Ok(());
            }
        }
        if !data.finish(&mut budget, false) {
            return Ok(());
        }
        let mut select = c.cached_prepare(
            "SELECT p.local_id,p.parent,
                    CASE WHEN EXISTS(SELECT 1 FROM atoms WHERE value='ruby') THEN
                      EXISTS(SELECT 1 FROM symbols_rows s
                             WHERE s.file_id=p.file_id AND s.local_id=p.local_id
                               AND s.kind_value IN (SELECT id FROM atoms WHERE value IN ('class','module','file')))
                    ELSE 0 END
             FROM scopes p WHERE p.file_id=?1 ORDER BY p.local_id",
        )?;
        for row in select.query_map([file], |r| {
            Ok(Scope {
                id: r.get(0)?,
                parent: r.get(1)?,
                ruby_barrier: r.get(2)?,
            })
        })? {
            data.parents.push(row?);
        }
        if !budget.reserve(&mut data.symbols, symbols) {
            return Ok(());
        }
        let mut select = c.cached_prepare(
            "SELECT local_id,id FROM symbols_rows WHERE file_id=?1 ORDER BY local_id",
        )?;
        for row in select.query_map([file], |r| Ok((r.get(0)?, r.get(1)?)))? {
            data.symbols.push(row?);
        }
        *self = data;
        Ok(())
    }

    pub(super) fn for_file(&self, file: i64) -> Option<&Self> {
        (self.file == Some(file)).then_some(self)
    }

    pub(super) fn symbol(&self, local: u32) -> Option<i64> {
        let pos = self
            .symbols
            .binary_search_by_key(&local, |&(key, _)| key)
            .ok()?;
        Some(self.symbols[pos].1)
    }

    fn scope(&self, id: u32) -> Option<&Scope> {
        if let Some(scope) = self.parents.get(id as usize)
            && scope.id == id
        {
            return Some(scope);
        }
        let at = self
            .parents
            .binary_search_by_key(&id, |scope| scope.id)
            .ok()?;
        Some(&self.parents[at])
    }

    pub(super) fn parent(&self, file: i64, scope: u32) -> Option<Option<u32>> {
        if self.file != Some(file) {
            return None;
        }
        Some(self.scope(scope)?.parent)
    }

    pub(super) fn stars(&self, scope: u32) -> impl Iterator<Item = (&str, Option<&str>)> {
        self.stars.iter().filter_map(move |&(_, index)| {
            let b = &self.entries[index].binding;
            if b.scope != scope {
                return None;
            }
            Some((b.module.as_deref()?, b.imported.as_deref()))
        })
    }

    pub(super) fn wildcard_scope(&self, file: i64, mut scope: u32) -> Option<u32> {
        if self.file != Some(file) {
            return Some(scope);
        }
        if self.stars.is_empty() {
            return None;
        }
        for _ in 0..1025 {
            if self.stars(scope).next().is_some() {
                return Some(scope);
            }
            match self.parent(file, scope) {
                Some(parent) => scope = parent?,
                None => return Some(scope),
            }
        }
        None
    }
}

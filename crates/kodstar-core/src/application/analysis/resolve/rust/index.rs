// Purpose: 전체 Rust 해석에서 모듈·소유자·상속 후보를 한 세대 동안만 보관.
// Pattern: Bounded Snapshot.
// Usage: 전체 해석 전에 선언을 읽고 소유자와 기반 관계를 순차 반영한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/rust/index/lookup.rs, crates/kodstar-core/src/application/analysis/resolve/prepared.rs.

pub(in super::super) mod atoms;
mod catalog;
mod lookup;
mod owners;
mod types;
use super::super::scopes::Scopes;
use catalog::Details;

use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use rusqlite::{Connection, Row};
use std::{cell::RefCell, collections::BTreeSet, mem::size_of};

struct Provider {
    package: i64,
    path: Box<str>,
    file: i64,
    owner: i64,
}

struct Symbol {
    id: i64,
    module: i64,
    package: i64,
    qualified: Box<str>,
    file_id: i64,
    local: u32,
    scope: u32,
    owner: Option<i64>,
    changed_owner: bool,
    kind: Box<str>,
    name_key: i64,
}

impl Symbol {
    fn key(&self) -> (i64, i64, &str) {
        (self.package, self.module, &self.qualified)
    }
}

struct Member {
    owner: i64,
    key: i64,
    id: i64,
}

pub(in super::super) enum ModuleSearch {
    UseSql,
    MissingProvider(String),
    Resolved,
}

pub(in super::super) struct Index {
    providers: Vec<Provider>,
    names: Vec<(Box<str>, i64)>,
    members: Vec<Member>,
    symbols: Vec<Symbol>,
    by_path: Vec<usize>,
    pub(in super::super) scopes: Scopes,
    pub(in super::super) atoms: Option<atoms::Atoms>,
    details: Details,
    bases: RefCell<BTreeSet<(i64, i64)>>,
    pub(in super::super) bytes: usize,
}

struct Budget<'a> {
    remaining: usize,
    cancel: &'a Cancellation,
}

impl Budget<'_> {
    fn vector<T>(&mut self, capacity: usize) -> Option<Vec<T>> {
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
    fn read<T>(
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

impl Index {
    pub(in super::super) fn record_base(&self, source: i64, target: i64) {
        self.bases.borrow_mut().insert((source, target));
    }

    pub(in super::super) fn load(
        c: &Connection,
        cancel: &Cancellation,
        limit: usize,
    ) -> Result<Option<Self>> {
        let eligible: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM files_rows WHERE language=(SELECT id FROM atoms WHERE value='rust'))
            AND NOT EXISTS(SELECT 1 FROM symbol_aliases)
            AND NOT EXISTS(SELECT 1 FROM diagnostics WHERE code IN ('source_syntax_partial','source_macro_incomplete'))
            AND NOT EXISTS(SELECT 1 FROM symbols_rows WHERE language<>(SELECT id FROM atoms WHERE value='rust'))
            AND NOT EXISTS(SELECT 1 FROM facts_rows WHERE language IS NOT (SELECT id FROM atoms WHERE value='rust'))
            AND NOT EXISTS(SELECT 1 FROM files f WHERE f.status='analyzed'
                AND (f.language<>'rust' OR NOT EXISTS(
                    SELECT 1 FROM symbols s WHERE s.file_id=f.id AND s.local_id=0 AND s.kind='file')))
            AND (SELECT count(*) FROM symbols_rows)<=?1",
            [limit / size_of::<Member>()],
            |r| r.get(0),
        )?;
        if !eligible {
            return Ok(None);
        }
        let mut budget = Budget {
            remaining: limit,
            cancel,
        };
        // namespace_paths takes precedence over the file owner for the same module.
        let Some(providers) = budget.read(
            c,
            "SELECT f.package_id AS package,f.module AS path,f.id AS file,s.id
             FROM files f JOIN symbols s ON s.file_id=f.id AND s.kind='file'
             WHERE f.language='rust' AND f.status='analyzed' AND NOT EXISTS(
                 SELECT 1 FROM namespace_paths n WHERE n.language=f.language_id AND n.package=f.package_id
                  AND n.name=f.module AND n.file_id=f.id)
             UNION ALL SELECT package,name,file_id,owner_id FROM namespace_paths
                WHERE language=(SELECT id FROM atoms WHERE value='rust')
             ORDER BY 1,2,3,4",
            &[1],
            |row| {
                Ok(Provider {
                    package: row.get(0)?,
                    path: row.get::<_, String>(1)?.into_boxed_str(),
                    file: row.get(2)?,
                    owner: row.get(3)?,
                })
            },
        )? else {
            return Ok(None);
        };
        let Some(names) = budget.read(
            c,
            "SELECT value,id FROM atoms WHERE id IN (
                SELECT name_key FROM symbols_rows UNION SELECT name_key FROM resolution_exports)
             ORDER BY value",
            &[0],
            |r| Ok((r.get::<_, String>(0)?.into_boxed_str(), r.get(1)?)),
        )?
        else {
            return Ok(None);
        };
        // Qualified declarations in separate impl blocks can have a different
        // lexical owner. Only the package, module and full path identify them.
        let Some(symbols) = budget.read(
            c,
            "SELECT s.id,f.module_id,f.package_id,s.qualified_name,s.kind,s.file_id,s.local_id,s.scope_id,s.owner_id,s.name_key_id
             FROM symbols s JOIN files f ON f.id=s.file_id ORDER BY s.id",
            &[3,4],
            |r| {
                Ok(Symbol {
                    id: r.get(0)?,
                    module: r.get(1)?,
                    package: r.get(2)?,
                    qualified: r.get::<_, String>(3)?.into_boxed_str(),
                    kind: r.get::<_,String>(4)?.into_boxed_str(),
                    file_id: r.get(5)?,
                    local: r.get(6)?,
                    scope: r.get(7)?,
                    owner: r.get(8)?,
                    changed_owner: false,
                    name_key: r.get(9)?,
                })
            },
        )?
        else {
            return Ok(None);
        };
        let Some(mut by_path) = budget.vector::<usize>(symbols.len()) else {
            return Ok(None);
        };
        by_path.extend(0..symbols.len());
        by_path.sort_unstable_by(|&a, &b| symbols[a].key().cmp(&symbols[b].key()));
        cancel.check()?;
        let count = symbols.iter().filter(|s| s.owner.is_some()).count();
        let Some(mut members) = budget.vector(count) else {
            return Ok(None);
        };
        members.extend(symbols.iter().filter_map(|s| {
            Some(Member {
                owner: s.owner?,
                key: s.name_key,
                id: s.id,
            })
        }));
        members.sort_unstable_by_key(|m| (m.owner, m.key, m.id));
        let Some(details) = Details::load(c, &mut budget, &symbols)? else {
            return Ok(None);
        };
        // Only a unique resolved base adds a pair. Charge one tree node per
        // input even though each node normally holds several pairs.
        let count: usize = c.query_row(
            "SELECT count(*) FROM facts_rows WHERE relation IN (SELECT id FROM atoms
                WHERE value IN ('inherits','implements','mixes_in'))",
            [],
            |r| r.get(0),
        )?;
        let Some(rest) = budget.remaining.checked_sub(count.saturating_mul(128)) else {
            return Ok(None);
        };
        // The atom table is optional. Give scopes priority even when the
        // initial estimate for the text pool turned out to be too generous.
        let mut atoms = atoms::Atoms::load(c, rest / 3, cancel)?;
        let scopes = loop {
            let available = rest - atoms.as_ref().map_or(0, atoms::Atoms::bytes);
            if let Some(scopes) = Scopes::load(c, available, cancel, atoms.as_ref())? {
                budget.remaining = available - scopes.bytes;
                break scopes;
            }
            if atoms.take().is_none() {
                return Ok(None);
            }
        };
        Ok(Some(Self {
            atoms,
            providers,
            names,
            members,
            symbols,
            by_path,
            details,
            scopes,
            bases: RefCell::default(),
            bytes: limit - budget.remaining,
        }))
    }
}

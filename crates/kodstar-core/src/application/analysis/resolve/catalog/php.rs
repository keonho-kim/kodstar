// Purpose: PHP의 클래스·함수·상수와 직접 선언한 멤버를 이름과 소유자 ID로 조회한다.
// Pattern: Sorted Inverted Index.
// Usage: Catalog가 전체 해석에서만 생성하며 복잡한 가시성은 기존 PHP 해석기에 맡긴다.
// Related: crates/kodstar-core/src/application/analysis/resolve/php/mod.rs, crates/kodstar-core/src/application/analysis/resolve/php/members.rs.

use super::{Atoms, Budget, Catalog};
use crate::application::analysis::resolve::Lookup;
use crate::domain::{diagnostics::Result, resolve::namespaces::Namespace};
use rusqlite::Connection;
use std::cmp::Ordering;

struct Entry {
    owner: u32,
    name: u32,
    id: u32,
    kind: u8,
}

pub(super) struct Names {
    globals: Vec<Entry>,
    members: Vec<Entry>,
    complex: Vec<u32>,
}

impl Names {
    pub(super) fn load(c: &Connection, budget: &mut Budget<'_>) -> Result<Option<Self>> {
        // SQLite NOCASE compares NUL-terminated prefixes specially.
        if !c.query_row(
            "SELECT EXISTS(SELECT 1 FROM temp.sqlite_schema WHERE name='php_global_names')
            AND NOT EXISTS(SELECT 1 FROM atoms WHERE instr(value,char(0))>0)",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(None);
        }
        let row = |r: &rusqlite::Row<'_>| {
            Ok(Entry {
                owner: r.get(0)?,
                name: r.get(1)?,
                id: r.get(2)?,
                kind: r.get(3)?,
            })
        };
        let Some(globals) = budget.read(
            c,
            "SELECT g.package,s.qualified_id,g.id,
              CASE WHEN k.value IN ('class','interface','trait','enum','type','module') THEN 1
                   WHEN k.value='function' THEN 2 ELSE 0 END
             FROM php_global_names g CROSS JOIN symbols_rows s ON s.id=g.id
             CROSS JOIN atoms k ON k.id=s.kind_value ORDER BY g.package,g.path,g.id",
            &[],
            row,
        )?
        else {
            return Ok(None);
        };
        // Same spelling in the field and callable namespaces remains distinct.
        let Some(members) = budget.read(
            c,
            "SELECT m.owner,s.name,m.id,2*m.callable+(m.visibility='public')
             FROM php_member_names m CROSS JOIN symbols_rows s ON s.id=m.id
             ORDER BY m.owner,m.name COLLATE NOCASE,m.id",
            &[],
            row,
        )?
        else {
            return Ok(None);
        };
        let Some(complex) = budget.read(
            c,
            "SELECT DISTINCT s.id FROM bindings_rows b JOIN symbols_rows s
                ON s.file_id=b.file_id AND s.local_id=b.target_local
             WHERE b.kind IN (SELECT id FROM atoms WHERE value IN ('php_trait_alias','php_trait_exclusion'))
             ORDER BY s.id",
            &[],
            |r| r.get(0),
        )? else {
            return Ok(None);
        };
        Ok(Some(Self {
            globals,
            members,
            complex,
        }))
    }
}

// Mirrors SQLite NOCASE without allocating a lowercase copy of every name.
fn named<'a>(rows: &'a [Entry], atoms: &Atoms, owner: u32, name: &str) -> Result<&'a [Entry]> {
    let compare = |row: &Entry| -> Result<Ordering> {
        if row.owner != owner {
            return Ok(row.owner.cmp(&owner));
        }
        let text = atoms.get(row.name.into())?;
        Ok(text
            .bytes()
            .map(|c| c.to_ascii_lowercase())
            .cmp(name.bytes().map(|c| c.to_ascii_lowercase())))
    };
    let (mut lo, mut hi) = (0, rows.len());
    while lo < hi {
        let at = lo + (hi - lo) / 2;
        if compare(&rows[at])? == Ordering::Less {
            lo = at + 1;
        } else {
            hi = at;
        }
    }
    let mut end = lo;
    while end < rows.len() && compare(&rows[end])? == Ordering::Equal {
        end += 1;
    }
    Ok(&rows[lo..end])
}

impl Catalog {
    pub(in super::super) fn php_global(
        &self,
        lookup: &Lookup<'_, '_>,
        package: i64,
        path: &str,
    ) -> Result<Option<bool>> {
        let (Some(data), Ok(owner)) = (&self.php, u32::try_from(package)) else {
            return Ok(None);
        };
        if path.contains('\0') || matches!(lookup.namespace, Namespace::Values) {
            return Ok(None);
        }
        let mut added = false;
        for item in named(&data.globals, &self.atoms, owner, path)? {
            if lookup.namespace == Namespace::Any
                || lookup.namespace == Namespace::Types && item.kind == 1
                || lookup.namespace == Namespace::Functions && item.kind == 2
            {
                added |= lookup.connection.cached_execute(
                    "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                    [item.id],
                )? > 0;
            }
        }
        Ok(Some(added))
    }

    pub(in super::super) fn php_member(
        &self,
        lookup: &Lookup<'_, '_>,
        name: &str,
        callable: bool,
    ) -> Result<bool> {
        let Some(data) = &self.php else {
            return Ok(false);
        };
        if name.contains('\0') {
            return Ok(false);
        }
        let Some(owner) = lookup.prepared.single_candidate()? else {
            return Ok(false);
        };
        let Ok(slot) = u32::try_from(owner) else {
            return Ok(false);
        };
        if data.complex.binary_search(&slot).is_ok() {
            return Ok(false);
        }
        let mut found = None;
        for item in named(&data.members, &self.atoms, slot, name)? {
            if (item.kind >= 2) != callable
                || (!callable && self.atoms.get(item.name.into())? != name)
            {
                continue;
            }
            if item.kind & 1 == 0 || found.is_some() {
                return Ok(false);
            }
            found = Some(item.id);
        }
        if found.is_none() && self.bases.binary_search_by_key(&slot, |v| v.0).is_ok() {
            return Ok(false);
        }
        lookup
            .connection
            .cached_execute("DELETE FROM resolution_candidates", [])?;
        if let Some(id) = found {
            lookup
                .connection
                .cached_execute("INSERT INTO resolution_candidates VALUES(?1)", [id])?;
        }
        Ok(true)
    }
}

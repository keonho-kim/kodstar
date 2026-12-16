// Purpose: 현재 Rust 파일의 이름 후보와 가시성 순서와 scope 부모를 해석 단계에서만 재사용.
// Pattern: Bounded File Snapshot.
// Usage: facts가 파일 전환 시 교체하고 bindings와 scope_imports가 조회.
// Related: crates/kodstar-core/src/application/analysis/resolve/prepared.rs, crates/kodstar-core/src/application/analysis/resolve/bindings.rs.

use super::super::Binding;
use crate::domain::diagnostics::Result;
use crate::infrastructure::index::cached::Sql;
use std::mem::size_of;

struct Entry {
    key: String,
    namespace: String,
    binding: Binding,
}

type Parent = (u32, Option<u32>);

#[derive(Default)]
pub(in super::super) struct Lexical {
    file: Option<i64>,
    entries: Vec<Entry>,
    parents: Vec<Parent>,
    wildcard: bool,
}

impl Lexical {
    pub(in super::super) fn load(&mut self, c: &Sql<'_>, file: i64, limit: usize) -> Result<()> {
        *self = Self::default();
        if limit == 0 {
            return Ok(());
        }
        let (names, scopes): (usize, usize) = c.cached_row(
            "SELECT (SELECT count(*) FROM bindings_rows WHERE file_id=?1),
                    (SELECT count(*) FROM scopes WHERE file_id=?1)",
            [file],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut bytes = names
            .saturating_mul(size_of::<Entry>())
            .saturating_add(scopes.saturating_mul(size_of::<Parent>()));
        if bytes > limit {
            return Ok(());
        }
        let mut entries = Vec::with_capacity(names);
        let mut select = c.cached_prepare(
            "SELECT scope_id,name_key,namespace,target_local,module_name,imported_name,
                    type_name,kind,start_byte,name='*' FROM bindings
             WHERE file_id=?1 AND kind<>'owner_hint' ORDER BY scope_id,name_key,start_byte DESC,id DESC",
        )?;
        let mut rows = select.query([file])?;
        while let Some(row) = rows.next()? {
            for i in [1, 2, 4, 5, 6, 7] {
                if let rusqlite::types::ValueRef::Text(text) = row.get_ref(i)? {
                    bytes = bytes.saturating_add(text.len());
                }
            }
            if bytes > limit {
                return Ok(());
            }
            self.wildcard |= row.get::<_, bool>(9)?;
            entries.push(Entry {
                key: row.get(1)?,
                namespace: row.get(2)?,
                binding: Binding {
                    scope: row.get(0)?,
                    target: row.get(3)?,
                    module: row.get(4)?,
                    imported: row.get(5)?,
                    type_name: row.get(6)?,
                    kind: row.get(7)?,
                    position: row.get(8)?,
                },
            });
        }
        let mut parents = Vec::with_capacity(scopes);
        let mut select = c.cached_prepare(
            "SELECT local_id,parent FROM scopes WHERE file_id=?1 ORDER BY local_id",
        )?;
        for row in select.query_map([file], |r| Ok((r.get(0)?, r.get(1)?)))? {
            parents.push(row?);
        }
        self.entries = entries;
        self.parents = parents;
        self.file = Some(file);
        Ok(())
    }

    // Exact spelling wins ties. Within a spelling the SQL load order
    // already puts the latest declaration (including equal offsets) first.
    pub(in super::super) fn binding(
        &self,
        file: i64,
        scope: u32,
        position: usize,
        name: &str,
        namespace: &str,
    ) -> Option<Option<Binding>> {
        if self.file != Some(file) {
            return None;
        }
        let mut first = None;
        let alias = name.trim_end_matches('!');
        for key in [name, alias] {
            let at = self
                .entries
                .partition_point(|e| (e.binding.scope, e.key.as_str()) < (scope, key));
            for entry in self.entries[at..]
                .iter()
                .take_while(|e| e.binding.scope == scope && e.key == key)
            {
                if namespace != "any" && entry.namespace != "any" && entry.namespace != namespace {
                    continue;
                }
                let binding = &entry.binding;
                if key != name && !matches!(binding.kind.as_str(), "import" | "export") {
                    continue;
                }
                if binding.visible_at(position) {
                    return Some(Some(binding.clone()));
                }
                first.get_or_insert(binding);
            }
            if namespace != "macro" || alias == name {
                break;
            }
        }
        Some(first.cloned())
    }

    pub(in super::super) fn parent(&self, file: i64, scope: u32) -> Option<Option<u32>> {
        if self.file != Some(file) {
            return None;
        }
        let at = self.parents.binary_search_by_key(&scope, |p| p.0).ok()?;
        Some(self.parents[at].1)
    }

    pub(in super::super) fn no_wildcard(&self, file: i64) -> bool {
        self.file == Some(file) && !self.wildcard
    }
}

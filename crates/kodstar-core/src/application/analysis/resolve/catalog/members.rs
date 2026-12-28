// Purpose: 언어별 후속 필터 전에 소유자·상속·동일 모듈 경로의 멤버 후보를 구한다.
// Pattern: Bounded Graph Traversal.
// Usage: members가 확정된 인덱스가 있을 때 시도하고 한도 초과 시 SQL로 다시 탐색한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/catalog.rs, crates/kodstar-core/src/application/analysis/resolve/members/inheritance.rs.

use super::Catalog;
use crate::domain::diagnostics::Result;
use crate::infrastructure::index::cached::Sql;

// Bounded stack scratch per call. Do not replace the live candidate set until
// the entire lookup fits, including all paths of a diamond or a cycle.
#[derive(Default)]
struct Set {
    ids: [u32; 32],
    count: usize,
}

impl Set {
    fn add(&mut self, id: u32) -> bool {
        if self.ids[..self.count].contains(&id) {
            return true;
        }
        let Some(slot) = self.ids.get_mut(self.count) else {
            return false;
        };
        *slot = id;
        self.count += 1;
        true
    }
}

impl Catalog {
    pub(in super::super) fn resolve_members(
        &self,
        c: &Sql<'_>,
        name: &str,
        keyed: bool,
    ) -> Result<bool> {
        let mut owners = Set::default();
        let mut found = Set::default();
        let mut select = c.cached_prepare("SELECT id FROM resolution_candidates")?;
        let mut rows = select.query([])?;
        while let Some(row) = rows.next()? {
            let raw: i64 = row.get(0)?;
            let Some(id) = self.canonical(raw) else {
                return Ok(false);
            };
            if !owners.add(id as u32) || !self.qualified_members(raw as usize, name, &mut found)? {
                return Ok(false);
            }
        }
        drop(rows);
        drop(select);
        if owners.count == 0 {
            return Ok(true);
        }
        if let Some(term) = self.term(|s| s.cmp(name))? {
            let members = if keyed && !self.keyed.is_empty() {
                &self.keyed
            } else {
                &self.members
            };
            let mut next = 0;
            while next < owners.count {
                let owner = owners.ids[next];
                next += 1;
                let start = members.partition_point(|&(o, k, _)| (o, k) < (owner, term));
                let mut shadows = false;
                for &(o, k, id) in &members[start..] {
                    if (o, k) != (owner, term) {
                        break;
                    }
                    if !found.add(id) {
                        return Ok(false);
                    }
                    shadows = true;
                }
                if shadows {
                    continue;
                }
                let base = self.bases.partition_point(|&(o, _)| o < owner);
                for &(o, parent) in &self.bases[base..] {
                    if o != owner {
                        break;
                    }
                    if !owners.add(parent) {
                        return Ok(false);
                    }
                }
            }
        }
        c.cached_execute("DELETE FROM resolution_candidates", [])?;
        for &id in &found.ids[..found.count] {
            c.cached_execute("INSERT INTO resolution_candidates VALUES(?1)", [id])?;
        }
        Ok(true)
    }

    fn qualified_members(&self, slot: usize, name: &str, found: &mut Set) -> Result<bool> {
        let path = self.qualified[slot];
        if path == 0 {
            return Ok(true);
        }
        let prefix = self.atoms.get(i64::from(path))?;
        // Compare the three borrowed pieces without allocating a joined string.
        let Some(full) = self.term(|s| {
            s.bytes().cmp(
                prefix
                    .bytes()
                    .chain(b"::".iter().copied())
                    .chain(name.bytes()),
            )
        })?
        else {
            return Ok(true);
        };
        let start = self.by_path.partition_point(|&(key, _)| key < full);
        for &(key, target) in &self.by_path[start..] {
            if key != full {
                break;
            }
            if self.modules[slot] == self.modules[target as usize] && !found.add(target) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

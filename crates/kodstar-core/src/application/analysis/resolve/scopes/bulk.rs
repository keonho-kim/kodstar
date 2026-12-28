// Purpose: 같은 분석 세대의 Rust 파일 문맥·이름 후보·상위 범위를 한도 안에서 일괄 로드.
// Pattern: Bounded Snapshot.
// Usage: Rust 전체 해석에서 Scopes::load가 완전한 결과 또는 SQL 폴백 신호를 반환.
// Related: crates/kodstar-core/src/application/analysis/resolve/scopes.rs, crates/kodstar-core/src/application/analysis/resolve/mod.rs.

use super::{ATOM_BINDINGS, Atoms, BINDINGS, Budget, FileContext, Lexical, Scope, Scopes};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
    languages::Language,
};
use crate::infrastructure::cache::paths::path_from_bytes;
use rusqlite::{Connection, types::ValueRef};
use std::cmp::Reverse;

const RUST_FILES: &str = "SELECT id FROM files_rows WHERE language IN (SELECT id FROM atoms WHERE value IN ('rust','auxiliary'))";

impl Lexical {
    pub(super) fn finish(&mut self, budget: &mut Budget) -> bool {
        // SQLite compares names as BINARY. Within an exact spelling, the
        // most recent declaration and then the highest binding ID win.
        let records = &self.records;
        let text = &self.text;
        self.entries.sort_unstable_by_key(|e| {
            let b = &records[e.slot as usize];
            (e.scope, e.key.get(text), Reverse(b.position), Reverse(b.id))
        });
        let mut at = 0;
        for scope in &mut self.parents {
            scope.start = at as u32;
            while self.entries.get(at).is_some_and(|e| e.scope == scope.id) {
                at += 1;
            }
            scope.end = at as u32;
        }
        if at != self.entries.len() {
            return false;
        }
        let imports = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| records[e.slot as usize].import)
            .map(|(slot, _)| slot as u32);
        if !budget.reserve(&mut self.imports, imports.clone().count()) {
            return false;
        }
        self.imports.extend(imports);
        let entries = &self.entries;
        self.imports.sort_unstable_by_key(|&i| {
            let e = &entries[i as usize];
            (e.scope, records[e.slot as usize].id)
        });
        self.complete = true;
        true
    }
}

impl Scopes {
    pub(in crate::application::analysis::resolve) fn load(
        c: &Connection,
        limit: usize,
        cancel: &Cancellation,
        atoms: Option<&Atoms>,
    ) -> Result<Option<Self>> {
        cancel.check()?;
        let count = c.query_row(&format!("SELECT count(*) FROM ({RUST_FILES})"), [], |r| {
            r.get(0)
        })?;
        let mut budget = Budget(limit);
        let mut files = Vec::new();
        if count == 0 || !budget.reserve(&mut files, count) {
            return Ok(None);
        }
        // Failed and partial inputs also have a file context. Filtering by
        // analysis status would turn their valid bindings into false misses.
        let mut statement = c.prepare(&format!(
            "SELECT f.id,f.module,f.package,f.path,f.declared_module,f.package_id,
                 (SELECT count(*) FROM bindings_rows b WHERE b.file_id=f.id),
                 (SELECT count(*) FROM scopes s WHERE s.file_id=f.id),f.language
             FROM files f WHERE f.id IN ({RUST_FILES}) ORDER BY f.id"
        ))?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            cancel.check()?;
            let id = row.get(0)?;
            let Some(lexical) = Lexical::new(id, row.get(6)?, row.get(7)?, &mut budget) else {
                return Ok(None);
            };
            for i in 1..=4 {
                if let ValueRef::Text(bytes) | ValueRef::Blob(bytes) = row.get_ref(i)?
                    && !budget.take(bytes.len())
                {
                    return Ok(None);
                }
            }
            files.push((
                FileContext {
                    id,
                    language: Language::Rust,
                    input_format: row
                        .get_ref(8)?
                        .as_str()
                        .map_err(rusqlite::Error::from)?
                        .parse()
                        .ok(),
                    module: row.get(1)?,
                    package: row.get(2)?,
                    path: path_from_bytes(
                        row.get_ref(3)?.as_blob().map_err(rusqlite::Error::from)?,
                    )?,
                    declared_namespace: row.get(4)?,
                    package_id: row.get(5)?,
                },
                lexical,
            ));
        }
        drop(rows);
        drop(statement);

        let mut paths = Vec::new();
        if !budget.reserve(&mut paths, files.len()) {
            return Ok(None);
        }
        paths.extend(0..files.len());
        paths.sort_unstable_by(|&a, &b| files[a].0.path.cmp(&files[b].0.path));
        let mut scopes = Self {
            files,
            paths,
            bytes: 0,
        };
        let query = if atoms.is_some() {
            format!("{ATOM_BINDINGS} NOT INDEXED WHERE b.file_id IN ({RUST_FILES})")
        } else {
            format!("{BINDINGS} WHERE b.file_id IN ({RUST_FILES})")
        };
        let mut bindings = c.prepare(&query)?;
        let mut rows = bindings.query([])?;
        while let Some(row) = rows.next()? {
            cancel.check()?;
            let file = scopes.index(row.get(10)?)?;
            if !scopes.files[file].1.push(row, &mut budget, atoms)? {
                return Ok(None);
            }
        }
        let mut parents = c.prepare(&format!(
            "SELECT file_id,local_id,parent FROM scopes WHERE file_id IN ({RUST_FILES})
             ORDER BY file_id,local_id"
        ))?;
        let mut rows = parents.query([])?;
        while let Some(row) = rows.next()? {
            cancel.check()?;
            let file = scopes.index(row.get(0)?)?;
            scopes.files[file]
                .1
                .parents
                .push(Scope::new(row.get(1)?, row.get(2)?));
        }
        for (_, data) in &mut scopes.files {
            cancel.check()?;
            if !data.finish(&mut budget) {
                return Ok(None);
            }
        }
        scopes.bytes = limit - budget.0;
        Ok(Some(scopes))
    }

    pub(in crate::application::analysis::resolve) fn file_at(
        &self,
        path: &std::path::Path,
    ) -> Option<i64> {
        let at = self
            .paths
            .binary_search_by(|&i| self.files[i].0.path.as_path().cmp(path))
            .ok()?;
        Some(self.files[self.paths[at]].0.id)
    }

    fn index(&self, id: i64) -> Result<usize> {
        if id > 0
            && self
                .files
                .get(id as usize - 1)
                .is_some_and(|(file, _)| file.id == id)
        {
            return Ok(id as usize - 1);
        }
        self.files
            .binary_search_by_key(&id, |(file, _)| file.id)
            .map_err(|_| Error::operation("Rust lexical scope has no owning file"))
    }

    pub(in crate::application::analysis::resolve) fn file(&self, id: i64) -> Option<&Lexical> {
        self.index(id).ok().map(|i| &self.files[i].1)
    }

    pub(in crate::application::analysis::resolve) fn context(
        &self,
        id: i64,
    ) -> Option<&FileContext> {
        self.index(id).ok().map(|i| &self.files[i].0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadowing_uses_latest_position_and_id_but_stars_follow_declaration_order() -> Result<()> {
        let db = Connection::open_in_memory()?;
        let mut query = db.prepare(
            "WITH sample(id,scope,key,ns,target,module,pos) AS (VALUES
                (2,0,'name','value',12,NULL,20),
                (1,0,'*','any',NULL,'first',10),
                (7,0,'name','type',17,NULL,30),
                (5,0,'name','value',15,NULL,20),
                (4,0,'*','any',NULL,'second',40),
                (8,1,'name','value',18,NULL,70),
                (6,0,'name','value',16,NULL,10))
             SELECT scope,key,ns,target,module,NULL,NULL,
                    CASE WHEN key='*' THEN 'import' ELSE 'function' END,
                    pos,key='*',1,id FROM sample",
        )?;
        let mut budget = Budget(16 * 1024);
        let mut data = Lexical::new(1, 7, 2, &mut budget).ok_or(rusqlite::Error::InvalidQuery)?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            assert!(data.push(row, &mut budget, None)?);
        }
        data.parents
            .extend([Scope::new(0, None), Scope::new(1, Some(0))]);
        assert!(data.finish(&mut budget));
        let target = |scope, ns| {
            data.binding(
                1,
                &crate::application::analysis::resolve::reuse::Key {
                    scope,
                    position: 100,
                    name: "name",
                    namespace: ns,
                    language: "rust",
                    ruby_method: false,
                },
            )
            .flatten()
            .and_then(|b| b.target)
        };
        assert_eq!(target(0, "value"), Some(15));
        assert_eq!(target(0, "type"), Some(17));
        assert_eq!(target(1, "value"), Some(18));
        assert_eq!(
            data.stars(0).collect::<Vec<_>>(),
            [("first", None), ("second", None)]
        );
        Ok(())
    }
}

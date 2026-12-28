// Purpose: 범위와 선언 순서로 정렬된 import에서 wildcard와 Go 기본 패키지를 구분한다.
// Pattern: Indexed Lookup.
// Usage: scope_imports가 파일 스냅샷이 완전할 때 사용한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/scope_imports.rs, crates/kodstar-core/src/application/analysis/resolve/scopes/bulk.rs.

use super::{Lexical, Record};

impl Lexical {
    fn imports_at(&self, scope: u32) -> impl Iterator<Item = &Record> {
        let start = self
            .imports
            .partition_point(|&i| self.entries[i as usize].scope < scope);
        self.imports[start..]
            .iter()
            .map(move |&i| &self.entries[i as usize])
            .take_while(move |e| e.scope == scope)
            .map(move |e| self.row(e))
    }

    pub(in super::super) fn stars(&self, scope: u32) -> impl Iterator<Item = (&str, Option<&str>)> {
        self.imports_at(scope)
            .filter(move |r| r.kind.get(&self.text) != "go_import")
            .filter_map(move |r| {
                Some((
                    r.module?.get(&self.text),
                    r.imported.map(|v| v.get(&self.text)),
                ))
            })
    }

    pub(in super::super) fn go_imports(&self, scope: u32) -> impl Iterator<Item = &str> {
        self.imports_at(scope)
            .filter(move |r| r.kind.get(&self.text) == "go_import")
            .filter_map(move |r| Some(r.module?.get(&self.text)))
    }

    pub(in super::super) fn wildcard_scope(&self, file: i64, mut scope: u32) -> Option<u32> {
        if self.for_file(file).is_none() {
            return Some(scope);
        }
        if self.imports.is_empty() {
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

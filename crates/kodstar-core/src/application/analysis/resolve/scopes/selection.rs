// Purpose: 현재 범위에서 언어별 가시성·우선순위와 전체 대상 집합을 구분해 선택.
// Pattern: Lexical Lookup.
// Usage: 파일 스냅샷이 완전한 경우 binding_for_key와 bare가 사용하고, 다른 파일은 SQL로 처리.
// Related: crates/kodstar-core/src/application/analysis/resolve/prepared.rs, crates/kodstar-core/src/application/analysis/resolve/bindings.rs, crates/kodstar-core/src/application/analysis/resolve/lexical.rs.

use super::{Binding, Entry, Lexical, Record, Role};
use crate::application::analysis::resolve::reuse::Key;

// Keep the language restrictions of BINDINGS separate from CANDIDATES.
// A declaration excluded from lexical selection can still supply a target.
fn allowed(kind: &str, language: &str, barrier: bool) -> bool {
    if kind == "owner_hint" {
        return false;
    }
    if barrier
        && matches!(
            kind,
            "local" | "parameter" | "parameter_default" | "call_result" | "alias"
        )
    {
        return false;
    }
    match language {
        "elixir" => kind != "elixir_import_exclusion",
        "php" => !matches!(
            kind,
            "php_method" | "php_trait_alias" | "php_trait_exclusion"
        ),
        "commonlisp" => matches!(
            kind,
            "lisp_local_function" | "local" | "parameter" | "parameter_default" | "alias"
        ),
        "go" => kind != "field",
        "javascript" | "typescript" => !matches!(
            kind,
            "export" | "export_type" | "commonjs_export_module" | "commonjs_export_exports"
        ),
        _ => true,
    }
}

impl Lexical {
    fn range(&self, scope: u32) -> &[Entry] {
        let Some(scope) = self.scope(scope) else {
            return &[];
        };
        &self.entries[scope.start as usize..scope.end as usize]
    }

    fn named(&self, scope: u32, key: &str) -> &[Entry] {
        let names = self.range(scope);
        let start = names.partition_point(|e| e.key.get(&self.text) < key);
        let rest = &names[start..];
        let same = |e: &Entry| e.key.get(&self.text) == key;
        if !rest.first().is_some_and(same) {
            return &[];
        }
        if !rest.get(1).is_some_and(same) {
            return &rest[..1];
        }
        &rest[..rest.partition_point(same)]
    }

    pub(in crate::application::analysis::resolve) fn callable_marker(
        &self,
        scope: u32,
        at: usize,
    ) -> Option<bool> {
        self.named(scope, "@callable-value")
            .iter()
            .map(|e| self.row(e))
            .find(|b| b.position == at && b.kind.get(&self.text) == "callable_value")
            .map(|b| b.module.is_some_and(|m| m.get(&self.text) == "getattr"))
    }

    pub(in crate::application::analysis::resolve) fn python_directive(
        &self,
        scope: u32,
        name: &str,
    ) -> bool {
        if !self.has_python_directives {
            return false;
        }
        self.named(scope, name).iter().any(|entry| {
            matches!(
                self.row(entry).kind.get(&self.text),
                "python_global" | "python_nonlocal"
            )
        })
    }

    fn matching<'a>(
        &'a self,
        scope: u32,
        name: &str,
        namespace: &'a str,
    ) -> impl Iterator<Item = &'a Record> + use<'a> {
        let alias = name.trim_end_matches('!');
        let aliases = if namespace == "macro" && alias != name {
            self.named(scope, alias)
        } else {
            &[]
        };
        self.named(scope, name)
            .iter()
            .chain(
                aliases.iter().filter(move |e| {
                    matches!(self.row(e).kind.get(&self.text), "import" | "export")
                }),
            )
            .map(move |e| self.row(e))
            .filter(move |b| {
                let ns = b.namespace.get(&self.text);
                namespace == "any" || ns == "any" || ns == namespace
            })
    }

    // Exact spellings precede macro aliases. Each slice is ordered by
    // descending position and ID, but a visible alias beats a future binding.
    pub(in crate::application::analysis::resolve) fn binding(
        &self,
        file: i64,
        key: &Key<'_>,
    ) -> Option<Option<Binding>> {
        self.for_file(file)?;
        if key.language == "php" && matches!(key.namespace, "type" | "function") {
            // SQLite NOCASE treats embedded NUL as an early terminator.
            if key.name.contains('\0') {
                return None;
            }
            return Some(self.php_binding(key));
        }
        let barrier = key.ruby_method
            && self
                .local(key.scope)
                .is_some_and(|s| matches!(s.role, Role::Module | Role::Barrier));
        let mut first = None;
        for b in self.matching(key.scope, key.name, key.namespace) {
            let kind = b.kind.get(&self.text);
            if !allowed(kind, key.language, barrier) {
                continue;
            }
            if Binding::visible(kind, b.position, key.position) {
                return Some(Some(b.binding(key.scope, &self.text)));
            }
            first.get_or_insert(b);
        }
        Some(first.map(|b| b.binding(key.scope, &self.text)))
    }

    fn php_names<'a>(&'a self, scope: u32, name: &'a str) -> impl Iterator<Item = &'a Entry> {
        self.range(scope)
            .iter()
            .filter(move |e| e.key.get(&self.text).eq_ignore_ascii_case(name))
    }

    fn php_binding(&self, key: &Key<'_>) -> Option<Binding> {
        self.php_names(key.scope, key.name)
            .filter(|e| {
                let b = self.row(e);
                let ns = b.namespace.get(&self.text);
                (ns == "any" || ns == key.namespace)
                    && allowed(b.kind.get(&self.text), key.language, false)
            })
            .max_by_key(|e| {
                let b = self.row(e);
                (
                    Binding::visible(b.kind.get(&self.text), b.position, key.position),
                    e.key.get(&self.text) == key.name,
                    b.position,
                    b.id,
                )
            })
            .map(|e| self.row(e).binding(key.scope, &self.text))
    }

    // PHP target selection uses the exact namespace even when the lexical
    // winner was an "any" binding. Only types and functions fold ASCII case.
    pub(in crate::application::analysis::resolve) fn php_targets<'a>(
        &'a self,
        scope: u32,
        name: &'a str,
        namespace: &'a str,
    ) -> impl Iterator<Item = u32> + use<'a> {
        let folded = matches!(namespace, "type" | "function");
        self.php_names(scope, name)
            .filter(move |e| {
                self.row(e).namespace.get(&self.text) == namespace
                    && (folded || e.key.get(&self.text) == name)
            })
            .filter_map(move |e| self.row(e).target)
    }

    pub(in crate::application::analysis::resolve) fn targets<'a>(
        &'a self,
        scope: u32,
        key: &str,
        namespace: &'a str,
    ) -> impl Iterator<Item = u32> + use<'a> {
        self.matching(scope, key, namespace)
            .filter_map(|b| b.target)
    }
}

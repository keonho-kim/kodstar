// Purpose: 현재 범위에서 언어별 가시성·우선순위와 전체 대상 집합을 구분해 선택.
// Pattern: Lexical Lookup.
// Usage: 파일 스냅샷이 완전한 경우 binding_for_key와 bare가 사용하고, 다른 파일은 SQL로 처리.
// Related: crates/kodstar-core/src/application/analysis/resolve/prepared.rs, crates/kodstar-core/src/application/analysis/resolve/bindings.rs, crates/kodstar-core/src/application/analysis/resolve/lexical.rs.

use super::{Binding, Entry, Lexical};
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
    fn named(&self, scope: u32, key: &str) -> &[Entry] {
        let at = self
            .entries
            .partition_point(|e| (e.binding.scope, e.key.as_str()) < (scope, key));
        let rest = &self.entries[at..];
        // Misses and single declarations need at most two comparisons.
        let same = |e: &Entry| e.binding.scope == scope && e.key == key;
        if !rest.first().is_some_and(same) {
            return &[];
        }
        if !rest.get(1).is_some_and(same) {
            return &rest[..1];
        }
        &rest[..rest.partition_point(same)]
    }

    fn matching<'a>(
        &'a self,
        scope: u32,
        name: &str,
        namespace: &'a str,
    ) -> impl Iterator<Item = &'a Binding> + use<'a> {
        let alias = name.trim_end_matches('!');
        let aliases = if namespace == "macro" && alias != name {
            self.named(scope, alias)
        } else {
            &[]
        };
        self.named(scope, name)
            .iter()
            .chain(
                aliases
                    .iter()
                    .filter(|e| matches!(e.binding.kind.as_str(), "import" | "export")),
            )
            .filter(move |e| namespace == "any" || e.namespace == "any" || e.namespace == namespace)
            .map(|e| &e.binding)
    }

    // Exact spellings precede macro aliases. Each slice is ordered by
    // descending position and ID, but a visible alias beats a future binding.
    pub(in crate::application::analysis::resolve) fn binding(
        &self,
        file: i64,
        key: &Key<'_>,
    ) -> Option<Option<Binding>> {
        if self.file != Some(file) {
            return None;
        }
        if key.language == "php" && matches!(key.namespace, "type" | "function") {
            // SQLite NOCASE treats embedded NUL as an early terminator.
            if key.name.contains('\0') {
                return None;
            }
            return Some(self.php_binding(key));
        }
        let barrier = key.ruby_method
            && self
                .scope(key.scope)
                .is_some_and(|scope| scope.ruby_barrier);
        let mut first = None;
        for binding in self.matching(key.scope, key.name, key.namespace) {
            if !allowed(&binding.kind, key.language, barrier) {
                continue;
            }
            if binding.visible_at(key.position) {
                return Some(Some(binding.clone()));
            }
            first.get_or_insert(binding);
        }
        Some(first.cloned())
    }

    fn php_binding(&self, key: &Key<'_>) -> Option<Binding> {
        let at = self
            .entries
            .partition_point(|e| e.binding.scope < key.scope);
        self.entries[at..]
            .iter()
            .take_while(|e| e.binding.scope == key.scope)
            .filter(|e| {
                (e.namespace == "any" || e.namespace == key.namespace)
                    && e.key.eq_ignore_ascii_case(key.name)
                    && allowed(&e.binding.kind, key.language, false)
            })
            .max_by_key(|e| {
                (
                    e.binding.visible_at(key.position),
                    e.key == key.name,
                    e.binding.position,
                    e.id,
                )
            })
            .map(|e| e.binding.clone())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::analysis::resolve::{preparation, prepared::Prepared};
    use crate::infrastructure::index::{self, cached::Sql};
    use rusqlite::params;

    #[test]
    fn file_and_sql_lookups_agree_on_shadowing_and_language_rules()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = tempfile::tempdir()?;
        let c = index::open(
            &temporary.path().join("index.sqlite"),
            temporary.path(),
            true,
            2 << 20,
        )?;
        index::prepare_write(&c)?;
        c.execute_batch(preparation::STAGING)?;
        c.execute_batch(
            "INSERT INTO files(id,path,language,module,path_module,path_package,package,content_hash,size,status)
             VALUES(1,X'61','ruby','m','m','p','p',zeroblob(32),100,'analyzed');
             INSERT INTO scopes VALUES(1,0,NULL,0,100);
             INSERT INTO symbols(id,file_id,local_id,scope_id,syntax_key,name,name_key,syntax_qualified_name,syntax_kind,language,signature,exported,start_byte,end_byte,line,column_byte,end_line,end_column_byte)
             VALUES(7,1,0,0,zeroblob(32),'m','m','m','file','ruby','',0,0,100,1,1,1,101);"
        )?;
        for (name, kind, start) in [
            ("Ref", "local", 7),
            ("ref", "local", 6),
            ("Ref", "php_method", 8),
            ("x", "local", 1),
            ("x", "owner_hint", 4),
            ("call", "import", 2),
            ("call!", "local", 5),
            ("f", "lisp_local_function", 1),
            ("f", "import", 2),
            ("field", "field", 2),
            ("mod", "elixir_import_exclusion", 5),
            ("out", "export", 5),
            ("out", "commonjs_export_exports", 5),
        ] {
            c.execute(
                "INSERT INTO bindings(file_id,scope_id,name,name_key,kind,namespace,start_byte,end_byte)
                 VALUES(1,0,?1,?1,?2,'any',?3,?3)",
                params![name, kind, start],
            )?;
        }
        let prepared = Prepared::new(&c)?;
        let mut snapshot = Lexical::default();
        snapshot.load(&Sql::new(&c)?, 1, 65536)?;
        for (language, namespace, name) in [
            ("php", "type", "Ref"),
            ("php", "function", "REF"),
            ("php", "value", "REF"),
            ("ruby", "any", "x"),
            ("python", "any", "x"),
            ("rust", "macro", "call!"),
            ("commonlisp", "any", "f"),
            ("go", "any", "field"),
            ("elixir", "any", "mod"),
            ("javascript", "any", "out"),
            ("typescript", "any", "out"),
        ] {
            for position in [3, 6, 10] {
                let ruby_method = language == "ruby";
                let key = Key {
                    scope: 0,
                    position,
                    language,
                    namespace,
                    ruby_method,
                    name,
                };
                let sql = prepared.binding(
                    params![
                        1,
                        0,
                        name,
                        position,
                        language,
                        namespace,
                        name.trim_end_matches('!'),
                        ruby_method
                    ],
                    language != "php" && namespace != "macro",
                )?;
                let loaded = snapshot.binding(1, &key).expect("snapshot fits");
                let winner = |b: Binding| (b.kind, b.position);
                assert_eq!(
                    loaded.map(winner),
                    sql.map(winner),
                    "{language} {name} at {position}"
                );
            }
        }
        Ok(())
    }
}

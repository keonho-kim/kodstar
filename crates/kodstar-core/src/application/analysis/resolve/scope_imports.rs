// Purpose: scope에서 명시한 wildcard import의 이름 해석.
// Pattern: Simple Module.
// Usage: lexical lookup이 직접 binding을 찾지 못한 경우 호출.
// Related: crates/kodstar-core/src/application/analysis/resolve/scopes.rs, crates/kodstar-core/src/application/analysis/resolve/modules/mod.rs.

use crate::application::analysis::resolve::{FileContext, Lookup};
use crate::domain::diagnostics::{Error, Result};
use crate::domain::languages::Language;
use rusqlite::params;

impl Lookup<'_, '_> {
    pub(super) fn scope_imports(
        &mut self,
        context: &FileContext,
        mut scope: u32,
        name: &str,
        depth: usize,
    ) -> Result<bool> {
        // Go's implicit package names are go_import bindings, not stars.
        if context.language != Language::Go {
            let loaded = self.preloaded_lexical(context.id)?;
            let prepared = self.prepared;
            let cache = prepared.lexical.borrow();
            let data = loaded.unwrap_or(&cache);
            let Some(start) = data.wildcard_scope(context.id, scope) else {
                return Ok(false);
            };
            scope = start;
            if self.jvm_lookup(context) && self.jvm_stars(context, scope, name, depth)? {
                return Ok(true);
            }
            // Python and Elixir can continue to an outer scope when a
            // wildcard is filtered. Keep their language-specific search below.
            if loaded.is_some()
                || (matches!(
                    context.language,
                    Language::Kotlin | Language::Java | Language::Swift
                ) && data.parent(context.id, scope).is_some())
            {
                let mut present = false;
                for (module, prefix) in data.stars(scope) {
                    self.star_target(context, scope, module, prefix, name, depth)?;
                    present = true;
                }
                if !present {
                    return Err(Error::operation("missing wildcard scope"));
                }
                return Ok(true);
            }
        }
        for _ in 0..1025 {
            if context.language == Language::Go {
                let mut defaults=self.connection.cached_prepare("SELECT module_name FROM bindings WHERE file_id=?1 AND scope_id=?2 AND kind='go_import' ORDER BY id")?;
                let defaults =
                    defaults.query_map(params![context.id, scope], |r| r.get::<_, String>(0))?;
                let mut present = false;
                for module in defaults {
                    let module = module?;
                    self.module_files(context, scope, &module, 64)?;
                    let matches:bool=self.connection.cached_row("SELECT EXISTS(SELECT 1 FROM files f JOIN resolution_modules m ON m.id=f.id WHERE m.depth=64 AND f.declared_module=?1)",[name],|r|r.get(0))?;
                    if matches {
                        self.module(context, scope, &module, None, depth + 1)?;
                        present = true;
                    }
                }
                if present {
                    return Ok(true);
                }
            }
            let mut imports = self.connection.cached_prepare("SELECT m.value,i.value FROM bindings_rows b
                JOIN atoms m ON m.id=b.module_name LEFT JOIN atoms i ON i.id=b.imported_name
                WHERE b.file_id=?1 AND b.scope_id=?2 AND b.name=(SELECT id FROM atoms WHERE value='*')
                AND b.kind IN (SELECT id FROM atoms WHERE value IN ('import','export','include')) ORDER BY b.id")?;
            let records = imports.query_map(params![context.id, scope], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })?;
            let mut present = false;
            for module in records {
                let (module, prefix) = module?;
                if context.language == Language::Elixir {
                    let excluded:bool=self.connection.cached_row("SELECT EXISTS(SELECT 1 FROM bindings WHERE file_id=?1 AND scope_id=?2 AND kind='elixir_import_exclusion' AND module_name=?3 AND name=?4)",params![context.id,scope,module,name],|r|r.get(0))?;
                    if excluded {
                        continue;
                    }
                }
                present = true;
                self.star_target(context, scope, &module, prefix.as_deref(), name, depth)?;
            }
            if present
                && (context.language != Language::Python
                    || self.has_externals()
                    || self.candidate_only
                    || self.connection.cached_row(
                        "SELECT EXISTS(SELECT 1 FROM resolution_candidates)",
                        [],
                        |r| r.get::<_, bool>(0),
                    )?)
            {
                return Ok(true);
            }
            let parent: Option<u32> = self.connection.cached_row(
                "SELECT parent FROM scopes WHERE file_id=?1 AND local_id=?2",
                params![context.id, scope],
                |r| r.get(0),
            )?;
            let Some(parent) = parent else { break };
            scope = parent;
        }
        Ok(false)
    }

    pub(super) fn star_target(
        &mut self,
        context: &FileContext,
        scope: u32,
        module: &str,
        prefix: Option<&str>,
        name: &str,
        depth: usize,
    ) -> Result<()> {
        let qualified = prefix
            .filter(|p| *p != "*")
            .map(|prefix| format!("{prefix}::{name}"));
        self.module_mode(
            context,
            scope,
            module,
            Some(qualified.as_deref().unwrap_or(name)),
            depth + 1,
            context.language == Language::Python,
        )
    }

    pub(super) fn go_import_matches(
        &mut self,
        context: &FileContext,
        module: &str,
        name: &str,
    ) -> Result<bool> {
        self.module_files(context, 0, module, 64)?;
        Ok(self.connection.cached_row("SELECT NOT EXISTS(SELECT 1 FROM resolution_modules WHERE depth=64) OR EXISTS(SELECT 1 FROM files f JOIN resolution_modules m ON m.id=f.id WHERE m.depth=64 AND f.declared_module=?1)",[name],|r|r.get(0))?)
    }
}

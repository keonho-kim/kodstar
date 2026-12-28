// Purpose: scope에서 명시한 wildcard import의 이름 해석.
// Pattern: Simple Module.
// Usage: lexical lookup이 직접 binding을 찾지 못한 경우 호출.
// Related: crates/kodstar-core/src/application/analysis/resolve/scopes.rs, crates/kodstar-core/src/application/analysis/resolve/modules/mod.rs.

use crate::application::analysis::resolve::{FileContext, Lookup};
use crate::domain::diagnostics::Result;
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
        let loaded = self.preloaded_lexical(context.id)?;
        let prepared = self.prepared;
        let cache = prepared.lexical.borrow();
        let lexical = loaded.or_else(|| cache.for_file(context.id));
        // Go's implicit package names are go_import bindings, not stars.
        if context.language != Language::Go {
            if let Some(data) = lexical {
                let Some(start) = data.wildcard_scope(context.id, scope) else {
                    return Ok(false);
                };
                scope = start;
            }
            if self.jvm_lookup(context) && self.jvm_stars(context, scope, name, depth)? {
                return Ok(true);
            }
        }
        for _ in 0..1025 {
            if context.language == Language::Go {
                let mut present = false;
                if let Some(data) = lexical {
                    for module in data.go_imports(scope) {
                        present |= self.go_default(context, scope, module, name, depth)?;
                    }
                } else {
                    let mut defaults=self.connection.cached_prepare(
                        "SELECT m.value FROM bindings_rows b CROSS JOIN atoms m ON m.id=b.module_name
                         WHERE b.file_id=?1 AND b.scope_id=?2 AND b.kind=(SELECT id FROM atoms WHERE value='go_import') ORDER BY b.id")?;
                    let defaults = defaults
                        .query_map(params![context.id, scope], |r| r.get::<_, String>(0))?;
                    for module in defaults {
                        present |= self.go_default(context, scope, &module?, name, depth)?;
                    }
                }
                if present {
                    return Ok(true);
                }
            }
            if matches!(context.language, Language::C | Language::Cpp)
                && scope == 0
                && context.id == self.origin_file
                && self.fact.is_some()
                && depth < 31
                && !name.contains("::")
                && !matches!(name, "*" | "default")
            {
                // C/C++ global wildcards are includes. Identify the matching
                // paths together before assigning conditionality to the call.
                if self.relation == "calls" && !self.receiver {
                    return self.header_calls(context, name);
                }
                if !self.prepared.module_exports
                    && let Some(index) = &prepared.headers
                    && let Some(site) = self.position
                    && let Some(result) = index.lookup(self, name, site)?
                {
                    return Ok(result);
                }
            }
            let mut present = false;
            if let Some(data) = lexical {
                for (module, prefix) in data.stars(scope) {
                    if !self.excluded(context, scope, module, name)? {
                        self.star_target(context, scope, module, prefix, name, depth)?;
                        present = true;
                    }
                }
            } else {
                let mut imports = self.connection.cached_prepare("SELECT m.value,i.value FROM bindings_rows b
                    JOIN atoms m ON m.id=b.module_name LEFT JOIN atoms i ON i.id=b.imported_name
                    WHERE b.file_id=?1 AND b.scope_id=?2 AND b.name=(SELECT id FROM atoms WHERE value='*')
                    AND b.kind IN (SELECT id FROM atoms WHERE value IN ('import','export','include')) ORDER BY b.id")?;
                let records = imports.query_map(params![context.id, scope], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                })?;
                for module in records {
                    let (module, prefix) = module?;
                    if !self.excluded(context, scope, &module, name)? {
                        self.star_target(context, scope, &module, prefix.as_deref(), name, depth)?;
                        present = true;
                    }
                }
            }
            if present
                && (context.language != Language::Python
                    || self.has_externals()
                    || self.candidate_only
                    || self.has_candidates()?)
            {
                return Ok(true);
            }
            let parent = match loaded.unwrap_or(&cache).parent(context.id, scope) {
                Some(parent) => parent,
                None => self.connection.cached_row(
                    "SELECT parent FROM scopes WHERE file_id=?1 AND local_id=?2",
                    params![context.id, scope],
                    |r| r.get(0),
                )?,
            };
            let Some(parent) = parent else { break };
            scope = parent;
        }
        Ok(false)
    }

    fn excluded(
        &self,
        context: &FileContext,
        scope: u32,
        module: &str,
        name: &str,
    ) -> Result<bool> {
        if context.language != Language::Elixir {
            return Ok(false);
        }
        Ok(self.connection.cached_row(
            "SELECT EXISTS(SELECT 1 FROM bindings WHERE file_id=?1 AND scope_id=?2
                AND kind='elixir_import_exclusion' AND module_name=?3 AND name=?4)",
            params![context.id, scope, module, name],
            |r| r.get(0),
        )?)
    }

    fn go_default(
        &mut self,
        context: &FileContext,
        scope: u32,
        module: &str,
        name: &str,
        depth: usize,
    ) -> Result<bool> {
        self.module_files(context, scope, module, 64)?;
        let matches: bool = self.connection.cached_row(
            "SELECT EXISTS(SELECT 1 FROM resolution_modules m CROSS JOIN files f ON m.id=f.id
             WHERE m.depth=64 AND f.declared_module=?1)",
            [name],
            |r| r.get(0),
        )?;
        if matches {
            self.module(context, scope, module, None, depth + 1)?;
        }
        Ok(matches)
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
}

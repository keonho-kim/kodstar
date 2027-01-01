// Purpose: Scope binding and lexical shadowing selection.
// Pattern: Simple Module.
// Usage: lexical expressions select their directly visible binding.
// Related: crates/kodstar-core/src/application/analysis/resolve/scopes.rs, crates/kodstar-core/src/application/analysis/resolve/lexical.rs.

use super::scopes::Lexical;
use crate::application::analysis::resolve::{Binding, FileContext, Lookup};
use crate::domain::diagnostics::{Error, Result};
use crate::domain::languages::Language;
use rusqlite::params;

impl Binding {
    // Keep the visibility priority used by the BINDINGS query in prepared.rs.
    pub(super) fn visible(kind: &str, start: usize, position: usize) -> bool {
        start <= position
            || matches!(
                kind,
                "function"
                    | "lisp_local_function"
                    | "type"
                    | "import"
                    | "export"
                    | "rust_constructor"
                    | "value_constructor"
                    | "value"
                    | "razor_injection"
            )
    }
}

impl<'operation> Lookup<'_, 'operation> {
    pub(super) fn preloaded_lexical(&self, file: i64) -> Result<Option<&'operation Lexical>> {
        let Some(work) = &self.ram else {
            return Ok(None);
        };
        let catalog = work.catalog;
        catalog
            .scopes
            .file(file)
            .map(Some)
            .ok_or_else(|| Error::operation("Rust lookup has no file scope"))
    }

    pub(super) fn binding(
        &mut self,
        context: &FileContext,
        scope: u32,
        position: usize,
        name: &str,
    ) -> Result<Option<Binding>> {
        let key = context.language.lookup_key(name);
        self.binding_for_key(context, scope, position, name, &key)
    }

    pub(super) fn binding_for_key(
        &mut self,
        context: &FileContext,
        scope: u32,
        position: usize,
        name: &str,
        key: &str,
    ) -> Result<Option<Binding>> {
        let lexical = self.preloaded_lexical(context.id)?;
        let ruby_method = if context.language == Language::Ruby {
            let cached = self.source.and_then(|id| {
                self.prepared
                    .lexical
                    .borrow()
                    .for_file(context.id)?
                    .method(id)
            });
            match cached {
                Some(value) => value,
                None => self.connection.cached_row(
                    "SELECT EXISTS(SELECT 1 FROM symbols s WHERE s.id=?1 AND s.kind IN ('method','function'))",
                    [self.source],|r|r.get::<_,bool>(0))?,
            }
        } else {
            false
        };
        let module = if context.language == Language::Elixir {
            match self.prepared.lexical.borrow().for_file(context.id) {
                Some(data) => data.nearest_module(scope),
                None => super::namespaces::nearest_module(self.connection, context.id, scope)?
                    .map(|m| m.0),
            }
        } else {
            None
        };
        let kind = smol_str::format_smolstr!("scope:{}", self.namespace.as_str());
        let mut path = super::paths::SymbolPath::new(key, scope);
        while let Some((mut scope, key)) = path.at() {
            if let Some(target) = self.python_scope(context, scope, key)? {
                let Some(target) = target else {
                    return Ok(None);
                };
                if target != scope {
                    path.jump(target)?;
                    scope = target;
                }
            }
            let request = super::reuse::Key {
                scope,
                position,
                language: context.language.as_str(),
                namespace: self.namespace.as_str(),
                ruby_method,
                name: key,
            };
            let binding = if let Some(data) = lexical {
                data.binding(context.id, &request)
                    .ok_or_else(|| Error::operation("Rust binding belongs to a different file"))?
            } else if let Some(result) =
                self.prepared.lexical.borrow().binding(context.id, &request)
            {
                result
            } else {
                self.prepared.reuse.borrow_mut().binding(
                    self.connection,
                    context.id,
                    request,
                    || {
                        self.prepared.binding(
                            params![
                                context.id,
                                scope,
                                key,
                                position,
                                context.language.as_str(),
                                self.namespace.as_str(),
                                key.trim_end_matches('!'),
                                ruby_method
                            ],
                            context.language != Language::Php && self.namespace.as_str() != "macro",
                        )
                    },
                )?
            };
            self.dependency(
                &kind,
                &smol_str::format_smolstr!("{}:{scope}:{key}", context.id),
                binding.is_some(),
            )?;
            if let Some(binding) = binding {
                if context.language == Language::Python && key == "getattr" {
                    self.getattr_shadowed = true;
                }
                if context.language == Language::Elixir
                    && binding.kind == "function"
                    && module != Some(binding.scope)
                {
                    return Ok(None);
                }
                if context.language == Language::Python
                    && binding.position > position
                    && !matches!(binding.kind.as_str(), "function" | "type" | "parameter")
                {
                    return Ok(Some(Binding {
                        scope: binding.scope,
                        target: None,
                        module: None,
                        imported: None,
                        type_name: None,
                        kind: "local".into(),
                        position: binding.position,
                    }));
                }
                if binding.kind == "go_import"
                    && let Some(module) = binding.module.as_deref()
                {
                    self.module_files(context, 0, module, 64)?;
                    let matches = self.connection.cached_row(
                        "SELECT NOT EXISTS(SELECT 1 FROM resolution_modules WHERE depth=64)
                         OR EXISTS(SELECT 1 FROM resolution_modules m CROSS JOIN files f ON m.id=f.id
                             WHERE m.depth=64 AND f.declared_module=?1)",
                        [name],|r|r.get::<_,bool>(0))?;
                    if !matches {
                        return Ok(None);
                    }
                }
                if binding.kind == "commonjs_import"
                    && name != "require"
                    && self
                        .binding(context, binding.scope, position, "require")?
                        .is_some()
                {
                    return Ok(Some(Binding {
                        scope: binding.scope,
                        target: None,
                        module: None,
                        imported: None,
                        type_name: None,
                        kind: "local".into(),
                        position: binding.position,
                    }));
                }
                if !Binding::visible(&binding.kind, binding.position, position)
                    && !matches!(
                        context.language,
                        Language::Python | Language::JavaScript | Language::TypeScript
                    )
                {
                    // Rust/C block bindings begin at their declaration; continue in the lexical parent.
                } else {
                    return Ok(Some(binding));
                }
            }
            let parent: Option<u32> = if let Some(data) = lexical {
                data.parent(context.id, scope)
                    .ok_or_else(|| Error::operation("missing Rust lexical scope"))?
            } else if let Some(parent) = self.prepared.lexical.borrow().parent(context.id, scope) {
                parent
            } else {
                self.connection.cached_row(
                    "SELECT parent FROM scopes WHERE file_id=?1 AND local_id=?2",
                    params![context.id, scope],
                    |row| row.get(0),
                )?
            };
            match parent {
                Some(parent) => path.jump(parent)?,
                None => break,
            }
        }
        Ok(None)
    }
}

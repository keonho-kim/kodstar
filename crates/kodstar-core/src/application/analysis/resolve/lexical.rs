// Purpose: scope·shadowing·receiver·멤버의 대상 해석.
// Pattern: Simple Module.
// Usage: fact별 Lookup이 lexical 해석을 수행.
// Related: crates/kodstar-core/src/application/analysis/resolve/mod.rs, crates/kodstar-core/src/application/analysis/resolve/modules/mod.rs.

use crate::application::analysis::resolve::builtins::builtin;
use crate::application::analysis::resolve::{FileContext, Lookup};
use crate::domain::diagnostics::Result;
use crate::domain::languages::Language;
use crate::domain::resolve;
use crate::domain::resolve::Reference;
use rusqlite::params;

impl Lookup<'_, '_> {
    pub(super) fn local_candidate(&self, data: &super::scopes::Lexical, local: u32) -> Result<()> {
        if let Some(id) = data.symbol(local) {
            self.connection.cached_execute(
                "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                [id],
            )?;
        }
        Ok(())
    }

    pub(super) fn has_candidates(&self) -> Result<bool> {
        if let Some(work) = &self.ram {
            return Ok(!work.ids.is_empty());
        }
        Ok(self.connection.cached_row(
            "SELECT EXISTS(SELECT 1 FROM resolution_candidates)",
            [],
            |r| r.get(0),
        )?)
    }

    pub(super) fn expression(
        &mut self,
        context: &FileContext,
        scope: u32,
        position: usize,
        expression: &str,
        depth: usize,
    ) -> Result<()> {
        let frame = self.external_scope()?;
        let java = (context.language == Language::Java)
            .then(|| crate::domain::resolve::java::call(expression))
            .flatten();
        let spelling = java.map_or(expression, |(_, spelling)| spelling);
        self.expression_inner(context, scope, position, spelling, depth)?;
        self.kotlin_call_targets()?;
        self.scala_call_targets(expression)?;
        if let Some((count, _)) = java {
            self.java_call_targets(count)?;
        }
        self.finish_external_scope(frame, true)
    }

    fn expression_inner(
        &mut self,
        context: &FileContext,
        scope: u32,
        position: usize,
        expression: &str,
        depth: usize,
    ) -> Result<()> {
        if depth >= 32 {
            self.reason = Some("alias or reexport cycle/depth limit");
            return Ok(());
        }
        if let Some(constructor) = expression.strip_prefix("@constructor:") {
            self.type_expression(context, scope, position, constructor, depth + 1)?;
            if let Some(work) = &mut self.ram {
                let catalog = work.catalog;
                work.restrict(|id| catalog.is_type(id, true))?;
            } else {
                self.connection.cached_execute("DELETE FROM resolution_candidates WHERE NOT EXISTS (SELECT 1 FROM symbols WHERE id=resolution_candidates.id AND (kind IN ('class','struct','enum','type')))",[])?;
            }
            self.ruby_constructor()?;
            return Ok(());
        }
        if let Some(result) = expression.strip_prefix("@result:") {
            self.continuations(context, scope, position, result, depth)?;
            return Ok(());
        }
        if let Some(member) = expression.strip_prefix("@super:") {
            return self.python_super(context, scope, position, member);
        }
        if context.language == Language::Php
            && self.php_expression(context, scope, position, expression, depth)?
        {
            return Ok(());
        }
        match resolve::reference(context.language, expression) {
            Reference::Dynamic => {
                self.reason = Some("dynamic callee or receiver expression");
                Ok(())
            }
            Reference::Bare(name) => self.bare(context, scope, position, &name, depth),
            Reference::LispPackage {
                package,
                symbol,
                external_only,
            } => self.lisp_qualified(context, scope, position, &package, &symbol, external_only),
            Reference::Qualified { receiver, member } => self.qualified(
                context,
                scope,
                position,
                expression,
                (&receiver, &member),
                depth,
            ),
        }
    }

    pub(super) fn bare(
        &mut self,
        context: &FileContext,
        scope: u32,
        position: usize,
        name: &str,
        depth: usize,
    ) -> Result<()> {
        let Some(super::paths::BindingPath {
            scope,
            symbol,
            binding,
        }) = self.follow_name(context, scope, position, name)?
        else {
            return Ok(());
        };
        let name = symbol.as_ref();
        let key = context.language.lookup_key(name);
        if let Some(binding) = binding {
            if binding.kind == "import_type"
                && matches!(self.relation, "calls" | "references" | "indirect_call")
                && !self.receiver
            {
                self.reason = Some("type-only import cannot establish a runtime value");
                return Ok(());
            }
            if binding.target.is_some() {
                self.rule = "lexical_binding";
                if let Some(lexical) = self.preloaded_lexical(context.id)? {
                    let work = self.ram.as_mut().ok_or_else(super::rust::work::fallback)?;
                    for local in lexical.targets(binding.scope, &key, self.namespace.as_str()) {
                        if let Some(id) = work.catalog.local(context.id, local) {
                            work.add(id)?;
                        }
                    }
                } else if let Some(data) = self.prepared.lexical.borrow().for_file(context.id) {
                    for local in data.targets(binding.scope, &key, self.namespace.as_str()) {
                        self.local_candidate(data, local)?;
                    }
                } else {
                    self.prepared.candidates(params![
                        context.id,
                        binding.scope,
                        key,
                        self.namespace.as_str(),
                        key.trim_end_matches('!')
                    ])?;
                }
                self.rust_targets()?;
                self.cxx_targets()?;
            } else if let Some(module) = binding.module {
                self.rule = "explicit_import";
                self.module(
                    context,
                    binding.scope,
                    &module,
                    binding.imported.as_deref(),
                    depth + 1,
                )?;
            } else if matches!(binding.kind.as_str(), "alias" | "rust_self_constructor") {
                if let Some(target) = binding.imported {
                    self.expression(context, binding.scope, binding.position, &target, depth + 1)?;
                }
            } else {
                self.reason =
                    Some("lexical binding shadows other definitions without an identified target");
            }
            return Ok(());
        }
        if context.language == Language::CommonLisp {
            return self.lisp_global(context, scope, &key);
        }
        if self.namespace_peers(context, scope, &key)? {
            return Ok(());
        }
        let ruby_call =
            context.language == Language::Ruby && matches!(self.relation, "calls" | "references");
        let implicit_first = ruby_call && name.chars().next().is_some_and(char::is_lowercase);
        if implicit_first && self.ruby_implicit(context, scope, name)? {
            return Ok(());
        }
        if matches!(
            context.language,
            Language::Java | Language::Kotlin | Language::Scala | Language::Swift
        ) && self.package_peers(context, &key)?
        {
            return Ok(());
        }
        if self.scope_imports(context, scope, name, depth)? {
            return Ok(());
        }
        if matches!(context.language, Language::C | Language::Cpp)
            && self.inline_call(context, name)?
        {
            return Ok(());
        }
        if self.rust_implicit_exported_macro(context, scope, name)? {
            return Ok(());
        }
        if ruby_call {
            // A missed wildcard import leaves the implicit receiver unchanged.
            if !implicit_first {
                self.ruby_implicit(context, scope, name)?;
            }
            return Ok(());
        }
        if context.language == Language::Go {
            self.package_peers(context, &key)?;
        }
        let found = self.has_candidates()?;
        self.dependency(
            "module_name",
            &format!("{}:{}:{key}", context.package, context.module),
            found,
        )?;
        if !found && builtin(context.language, name, self.relation) {
            self.external_target(&format!("builtin:{}:{name}", context.language.as_str()))?;
            self.rule = "language_builtin";
        }
        Ok(())
    }
}

pub(super) fn receiver_type(language: Language, raw: &str) -> &str {
    let raw = raw.trim_matches(['&', '*']).trim();
    let raw = raw.strip_prefix("dyn ").unwrap_or(raw);
    if matches!(
        language,
        Language::Swift | Language::Kotlin | Language::CSharp
    ) {
        raw.trim_end_matches(['?', '!'])
    } else if matches!(language, Language::Go | Language::Scala) {
        raw.split('[').next().unwrap_or(raw)
    } else {
        raw
    }
}

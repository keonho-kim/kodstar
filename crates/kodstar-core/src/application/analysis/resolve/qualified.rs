// Purpose: Receiver binding·타입·namespace를 통한 한정 참조 해석.
// Pattern: Simple Module.
// Usage: lexical expression 분류기가 receiver와 member를 전달.
// Related: crates/kodstar-core/src/application/analysis/resolve/lexical.rs, crates/kodstar-core/src/application/analysis/resolve/members.rs.

use crate::application::analysis::resolve::lexical::receiver_type;
use crate::application::analysis::resolve::{FileContext, Lookup};
use crate::domain::diagnostics::Result;
use crate::domain::languages::Language;

impl Lookup<'_, '_> {
    pub(super) fn qualified(
        &mut self,
        context: &FileContext,
        scope: u32,
        position: usize,
        expression: &str,
        (receiver, member): (&str, &str),
        depth: usize,
    ) -> Result<()> {
        let type_path = matches!(context.language, Language::Kotlin | Language::Scala)
            && self.namespace == crate::domain::resolve::namespaces::Namespace::Types
            || context.language == Language::Php && !expression.starts_with('$')
            || context.language == Language::Rust
                && expression
                    .rfind("::")
                    .is_some_and(|i| expression.rfind('.').is_none_or(|d| i > d));
        if !receiver.contains(['.', ':'])
            && let Some(binding) =
                self.receiver_binding(context, scope, position, receiver, type_path)?
        {
            if binding.kind == "call_result" {
                if let Some(producer) = binding.imported.as_deref() {
                    self.call_result(
                        context,
                        binding.scope,
                        binding.position,
                        producer,
                        depth + 1,
                    )?;
                    self.members(member)?;
                }
                return Ok(());
            }
            if binding.kind == "import_type"
                && matches!(self.relation, "calls" | "references" | "indirect_call")
            {
                self.reason = Some("type-only import cannot establish a runtime value");
                return Ok(());
            }
            if let Some(module) = &binding.module {
                let path = binding
                    .imported
                    .as_ref()
                    .map(|imported| format!("{imported}::{member}"));
                return self.module(
                    context,
                    binding.scope,
                    module,
                    Some(path.as_deref().unwrap_or(member)),
                    depth + 1,
                );
            }
            if let Some(type_name) = &binding.type_name {
                self.type_expression(
                    context,
                    binding.scope,
                    binding.position,
                    receiver_type(context.language, type_name),
                    depth + 1,
                )?;
                if let Some(work) = &mut self.ram {
                    let catalog = work.catalog;
                    work.restrict(|id| catalog.is_type(id, false))?;
                } else {
                    self.connection.cached_execute("DELETE FROM resolution_candidates WHERE NOT EXISTS (SELECT 1 FROM symbols WHERE id=resolution_candidates.id AND (kind IN ('class','struct','enum','type','interface','trait')))",[])?;
                }
                return self.members(member);
            }
            if binding.target.is_none() && binding.kind != "alias" {
                if binding.kind == "parameter"
                    && self.pytest_fixture(context, binding.scope, receiver, depth + 1)?
                {
                    return self.members(member);
                }
                self.reason = Some("receiver type is not statically established");
                return Ok(());
            }
        }
        // Descend to the innermost receiver once. Each hop consumes a
        // member in source order, using the previous target as its scope.
        // A package prefix remains whole until its namespace is known.
        let mut pending = super::paths::SymbolPath::new(member, scope);
        let mut head = receiver;
        if receiver.contains('.')
            && !receiver.contains([':', '(', '[', '<'])
            && let Some((first, _)) = receiver.split_once('.')
            && self
                .receiver_binding(context, scope, position, first, type_path)?
                .is_some()
        {
            while let Some((prefix, part)) = head.rsplit_once('.') {
                if !prefix.contains('.') || part.is_empty() {
                    break;
                }
                pending.push(part);
                head = prefix;
            }
        }
        self.receiver_expression(context, scope, position, head, depth + 1, type_path)?;
        if self.has_candidates()? || self.has_externals() {
            while let Some(part) = pending.pop() {
                self.members(part)?;
                if !self.has_candidates()? && !self.has_externals() {
                    break;
                }
            }
            return Ok(());
        }
        if matches!(context.language, Language::Kotlin | Language::Swift) {
            let head = receiver
                .split(['.', ':'])
                .find(|s| !s.is_empty())
                .unwrap_or(receiver);
            if self.binding(context, scope, position, head)?.is_some() {
                self.reason = Some("a lexical receiver shadows the package path");
                return Ok(());
            }
        }
        if self.declared_namespace(context, receiver)? {
            if !self.candidate_only {
                self.reason = None;
            }
            return self.module(context, scope, receiver, Some(member), depth + 1);
        }
        if context.language == Language::Cpp
            && depth == 0
            && expression.contains('.')
            && self.cpp_field_call(context, position, receiver, member)?
        {
            return Ok(());
        }
        if context.language == Language::Cpp
            && self.cpp_namespace_macro(context, scope, position, expression)?
        {
            return Ok(());
        }
        if context.language == Language::Rust
            && matches!(
                receiver.split("::").next(),
                Some("crate" | "self" | "super")
            )
        {
            return self.module(context, scope, receiver, Some(member), depth + 1);
        }
        self.reason = Some("receiver has no identified lexical binding or namespace");
        Ok(())
    }
}

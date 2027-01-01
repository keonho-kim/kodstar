// Purpose: Discharge complete single-file name proofs without SQL candidate staging.
// Pattern: Local stack-graph stitching.
// Usage: Fact scans attempt this only when there is no project-wide ambiguity or recovery.
// Related: crates/kodstar-core/src/application/analysis/resolve/scopes/selection.rs, crates/kodstar-core/src/application/analysis/resolve/paths.rs.

use super::super::{paths::SymbolPath, reuse::Key};
use super::{Connection, FileContext, Input, Language, Prepared, RelationKind, Result};
use crate::domain::resolve::namespaces::Namespace;
use crate::infrastructure::index::relations::bulk::Edge;
use smol_str::format_smolstr;

impl Input {
    pub(super) fn local(
        &self,
        c: &Connection<'_>,
        prepared: &Prepared<'_>,
        file: &FileContext,
    ) -> Result<bool> {
        let Some(buffer) = &prepared.buffer else {
            return Ok(false);
        };
        let key = self.expression.as_str();
        let call = self.relation == RelationKind::Calls;
        if !(call
            || matches!(
                self.relation,
                RelationKind::References | RelationKind::IndirectCall
            ))
            || !matches!(
                self.language,
                Language::Python
                    | Language::JavaScript
                    | Language::TypeScript
                    | Language::Go
                    | Language::Rust
            )
            || file
                .input_format
                .is_some_and(|input| input != self.language)
            || self.language != file.language
            || key.is_empty()
            || !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            return Ok(false);
        }
        let lexical = prepared.lexical.borrow();
        let Some(graph) = lexical.for_file(file.id) else {
            return Ok(false);
        };
        if !call && graph.callable_marker(self.scope, self.position) != Some(false) {
            return Ok(false);
        }
        let ns = Namespace::usage(self.language, self.relation.as_str(), key).as_str();
        let mut path = SymbolPath::new(key, self.scope);
        let resolved = loop {
            let Some((scope, name)) = path.at() else {
                return Ok(false);
            };
            if self.language == Language::Python && graph.python_directive(scope, name) {
                return Ok(false);
            }
            let request = Key {
                scope,
                position: self.position,
                language: self.language.as_str(),
                namespace: ns,
                ruby_method: false,
                name,
            };
            match graph.binding(file.id, &request) {
                Some(Some(b)) if call && b.kind == "function" && b.module.is_none() => {
                    let mut targets = graph.targets(scope, name, ns);
                    let Some(target) = targets.next().and_then(|id| graph.symbol(id)) else {
                        return Ok(false);
                    };
                    if targets.next().is_some() {
                        return Ok(false);
                    }
                    break Some(target);
                }
                Some(Some(b))
                    if !call
                        && b.kind == "parameter"
                        && b.target.is_none()
                        && b.position <= self.position =>
                {
                    break None;
                }
                Some(None) => {
                    let Some(Some(parent)) = graph.parent(file.id, scope) else {
                        return Ok(false);
                    };
                    path.jump(parent)?;
                }
                _ => return Ok(false),
            }
        };
        // Commit observations only after proof, including every shadowing miss.
        let mut journal = prepared.journal.borrow_mut();
        let kind = format_smolstr!("scope:{ns}");
        for (scope, found) in path.observations() {
            journal.record(
                file.id,
                self.fact,
                &kind,
                &format_smolstr!("{}:{scope}:{key}", file.id),
                found,
            )?;
        }
        if let Some(target) = resolved {
            journal.record(
                file.id,
                self.fact,
                "expression",
                &format_smolstr!(
                    "{}:{}:{}:{key}",
                    file.language.as_str(),
                    file.module,
                    self.scope
                ),
                true,
            )?;
            buffer.borrow_mut().push(
                c,
                Edge {
                    file: file.id,
                    source: self.source,
                    fact: self.fact,
                    target: Some(target),
                    external: None,
                    state: "resolved",
                    rule: "lexical_binding",
                    reason: None,
                },
            )?;
        } else {
            journal.record(file.id, self.fact, "callable_value", key, false)?;
        }
        Ok(true)
    }
}

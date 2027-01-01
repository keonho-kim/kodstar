// Purpose: Protect local functions passed around as values from accidental removal.
// Pattern: Bounded Set Intersection.
// Usage: The AST walk records value positions and private declarations in either order.
// Related: crates/kodstar-core/src/infrastructure/parse/walk.rs, crates/kodstar-core/src/application/query/unused.rs.

use super::{span, text};
use crate::domain::{
    diagnostics::Result,
    facts::{Binding, Fact},
    source::SourceSpan,
};
use std::collections::HashSet;
use tree_sitter::Node;

#[derive(Default)]
pub(super) struct Escapes<'a> {
    values: HashSet<&'a str>,
    definitions: Vec<(&'a str, SourceSpan)>,
    overflow: Option<SourceSpan>,
}

impl<'a> Escapes<'a> {
    pub(super) fn define(&mut self, name: Node<'_>, source: &'a [u8]) {
        if self.definitions.len() < 1024 {
            self.definitions.push((text(name, source), span(name)));
        } else if self.overflow.is_none() {
            self.overflow = Some(span(name));
        }
    }

    pub(super) fn observe(&mut self, node: Node<'_>, parent: Node<'_>, source: &'a [u8]) {
        // Direct calls have precise graph edges. Value positions may register a
        // callback with no indexed caller, including uses before the definition.
        if self.overflow.is_some()
            || !matches!(
                parent.kind(),
                "arguments"
                    | "argument_list"
                    | "argument"
                    | "value_argument"
                    | "method_reference"
                    | "callable_reference"
                    | "member_access_expression"
                    | "navigation_expression"
                    | "reference_expression"
                    | "pointer_expression"
                    | "initializer_list"
                    | "initializer_pair"
                    | "return_statement"
                    | "return_expression"
                    | "assignment_expression"
                    | "array_expression"
                    | "tuple_expression"
                    | "expression_list"
                    | "let_declaration"
                    | "init_declarator"
                    | "field_initializer"
                    | "literal_element"
                    | "token_tree"
                    | "block"
                    | "cast_expression"
                    | "type_cast_expression"
                    | "parenthesized_expression"
                    | "conditional_expression"
                    | "array"
                    | "tuple"
                    | "pair"
                    | "assignment"
                    | "list"
                    | "object"
                    | "set"
                    | "shorthand_field_initializer"
            )
        {
            return;
        }
        if self.values.len() < 4096 {
            self.values.insert(text(node, source));
        } else {
            self.overflow = Some(span(node));
        }
    }

    pub(super) fn finish(self, emit: &mut dyn FnMut(Fact) -> Result<()>) -> Result<()> {
        // Shadowing can hide a suggestion, but must never invent a call edge.
        // When the scratch budget fills, protect the whole file with one marker.
        let protect = |name, span| {
            Fact::Binding(Binding {
                scope: 0,
                name: "@function-value".into(),
                target: None,
                module: None,
                imported_name: name,
                type_name: None,
                kind: "function_value",
                span,
            })
        };
        if let Some(at) = self.overflow {
            return emit(protect(None, at));
        }
        for (name, at) in self.definitions {
            if self.values.contains(name) {
                emit(protect(Some(name.to_owned()), at))?;
            }
        }
        Ok(())
    }
}

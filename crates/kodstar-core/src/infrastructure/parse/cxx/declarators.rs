// Purpose: C/C++ declarator traversal and indirect return type spelling.
// Pattern: Simple Module.
// Usage: C/C++ extraction and shared type/parameter traversal use these nodes.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/mod.rs.

use crate::domain::diagnostics::Result;
use crate::infrastructure::parse::{Extractor, text};
use tree_sitter::Node;

// The C++ grammar omits the declarator field after & and &&.
pub(in crate::infrastructure::parse) fn nested(node: Node<'_>) -> Option<Node<'_>> {
    if node.kind() == "reference_declarator" {
        let mut cursor = node.walk();
        return node
            .named_children(&mut cursor)
            .take(32)
            .find(|n| !n.is_extra());
    }
    node.child_by_field_name("declarator")
}

pub(in crate::infrastructure::parse) fn declarator(mut node: Node<'_>) -> Option<Node<'_>> {
    for _ in 0..64 {
        if node.kind() == "function_declarator" {
            if callable_name(node)?.kind() == "parenthesized_declarator" {
                return None;
            }
            return Some(node);
        }
        node = nested(node)?;
    }
    None
}

// C++ permits the reference operator on either side of the function
// declarator in the syntax tree. Parentheses still stop the traversal.
pub(super) fn callable_name(function: Node<'_>) -> Option<Node<'_>> {
    let mut name = nested(function)?;
    for _ in 0..64 {
        if !matches!(name.kind(), "pointer_declarator" | "reference_declarator") {
            return Some(name);
        }
        name = nested(name)?;
    }
    None
}

fn return_operator(node: Node<'_>) -> Option<Node<'_>> {
    let mut child = nested(node)?;
    if child.kind() == "function_declarator" {
        child = nested(child)?;
    }
    matches!(child.kind(), "pointer_declarator" | "reference_declarator").then_some(child)
}

fn qualifier<'a>(token: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    if token.kind() != "type_qualifier" {
        return None;
    }
    let word = text(token, source);
    matches!(word, "const" | "volatile" | "restrict" | "_Atomic").then_some(word)
}

impl Extractor<'_> {
    // Use the same spelling for displayed signatures and declaration matching.
    // Only consume the outer return operators, never the callable's parameters.
    pub(in crate::infrastructure::parse) fn cxx_result_type(
        &self,
        node: Node<'_>,
        result: &str,
        signature: &mut String,
    ) -> Result<()> {
        let mut wrapper = return_operator(node);
        if let Some(first) = wrapper {
            let mut cursor = node.walk();
            for token in node.named_children(&mut cursor) {
                if token == first {
                    break;
                }
                self.cancel.check()?;
                if let Some(spelling) = qualifier(token, self.source) {
                    self.append_signature(signature, &[spelling, " "])?;
                }
            }
        }
        self.append_signature(signature, &[result])?;
        for _ in 0..64 {
            let Some(current) = wrapper else { break };
            let mut cursor = current.walk();
            for token in current.children(&mut cursor) {
                self.cancel.check()?;
                if matches!(token.kind(), "*" | "&" | "&&") {
                    self.append_signature(signature, &[token.kind()])?;
                } else if let Some(spelling) = qualifier(token, self.source) {
                    self.append_signature(signature, &[" ", spelling])?;
                }
            }
            wrapper = return_operator(current);
        }
        Ok(())
    }
}

pub(in crate::infrastructure::parse) fn leaf(mut node: Node<'_>) -> Node<'_> {
    for _ in 0..64 {
        if node.kind() != "qualified_identifier" {
            break;
        }
        let Some(name) = node.child_by_field_name("name") else {
            break;
        };
        node = name;
    }
    node
}

pub(in crate::infrastructure::parse) fn value_name(mut node: Node<'_>) -> Option<Node<'_>> {
    for _ in 0..64 {
        match node.kind() {
            "field_identifier" | "identifier" => return Some(node),
            "function_declarator"
                if !node
                    .child_by_field_name("declarator")
                    .is_some_and(|n| n.kind() == "parenthesized_declarator") =>
            {
                return None;
            }
            "pointer_declarator"
            | "array_declarator"
            | "reference_declarator"
            | "parenthesized_declarator"
            | "function_declarator"
            | "init_declarator" => {
                node = node
                    .child_by_field_name("declarator")
                    .or_else(|| node.named_child(0))?;
            }
            _ => return None,
        }
    }
    None
}

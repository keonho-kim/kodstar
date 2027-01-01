// Purpose: Prove literal names at static reflection, contract and value-transfer sites.
// Pattern: Bounded syntax evaluation.
// Usage: Syntax adapters request a value before emitting an inferred relationship.
// Related: crates/kodstar-core/src/infrastructure/parse/contracts.rs, crates/kodstar-core/src/infrastructure/parse/program/constants.rs.

use super::text;
use tree_sitter::Node;
pub(super) fn literal(node: Node<'_>, source: &[u8], depth: usize) -> Option<String> {
    if depth >= 8 || node.byte_range().len() > 4096 {
        return None;
    }
    if node.kind() == "element_value_pair" {
        let key = text(node.child_by_field_name("key")?, source);
        if !matches!(key, "value" | "name" | "path" | "topics" | "queues") {
            return None;
        }
        return literal(node.child_by_field_name("value")?, source, depth + 1);
    }
    if node.kind() == "identifier" {
        // Follow dominating, immutable declarations only. Never cross an
        // unexamined scope or a parameter with the same spelling.
        if let Some(value) = assigned(node, source) {
            return literal(value, source, depth + 1);
        }
        let name = text(node, source);
        let mut child = node;
        let mut remaining = 96usize;
        while let Some(parent) = child.parent() {
            remaining = remaining.checked_sub(1)?;
            if let Some(params) = parent
                .child_by_field_name("parameters")
                .or_else(|| parent.child_by_field_name("parameter"))
                && text(params, source)
                    .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
                    .any(|p| p == name)
            {
                return None;
            }
            if matches!(
                parent.kind(),
                "statement_block" | "program" | "block" | "source_file"
            ) {
                for statement in parent.named_children(&mut parent.walk()) {
                    remaining = remaining.checked_sub(1)?;
                    let decl = statement
                        .child_by_field_name("declaration")
                        .unwrap_or(statement);
                    if !matches!(
                        decl.kind(),
                        "lexical_declaration"
                            | "variable_declaration"
                            | "const_item"
                            | "let_declaration"
                    ) {
                        continue;
                    }
                    let immutable = decl.kind() == "const_item"
                        || decl.child(0).is_some_and(|v| v.kind() == "const");
                    let binding = if decl.kind() == "const_item" {
                        decl
                    } else {
                        decl.named_child(0)?
                    };
                    if binding
                        .child_by_field_name("name")
                        .or_else(|| binding.child_by_field_name("pattern"))
                        .is_some_and(|id| text(id, source) == name)
                    {
                        if !immutable || binding.end_byte() > child.start_byte() {
                            return None;
                        }
                        return literal(binding.child_by_field_name("value")?, source, depth + 1);
                    }
                    if decl.kind() == "lexical_declaration" && decl.named_child_count() != 1 {
                        return None;
                    }
                }
            }
            child = parent;
        }
        return None;
    }
    if matches!(node.kind(), "binary_expression" | "binary_operator") {
        let left = node.child_by_field_name("left")?;
        let right = node.child_by_field_name("right")?;
        if source[left.end_byte()..right.start_byte()].trim_ascii() != b"+" {
            return None;
        }
        let joined = literal(left, source, depth + 1)? + &literal(right, source, depth + 1)?;
        return (joined.len() <= 4096).then_some(joined);
    }
    string(node, source).map(str::to_owned)
}

pub(super) fn string<'a>(node: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    if !matches!(
        node.kind(),
        "string"
            | "string_literal"
            | "interpreted_string_literal"
            | "template_string"
            | "line_string_literal"
            | "str_lit"
    ) {
        return None;
    }
    let s = text(node, source);
    let quote = s.chars().next()?;
    if !matches!(quote, '\'' | '"' | '\x60') {
        return None;
    }
    let s = s.strip_prefix(quote)?.strip_suffix(quote)?;
    (!s.contains(['\\', quote]) && !s.contains("\x24{") && !s.chars().any(char::is_control))
        .then_some(s)
}

/// Search only the reaching straight-line definition. Cross a control split
/// or a possible rebinding and this name has no single static value.
pub(super) fn assigned<'a>(node: Node<'a>, source: &[u8]) -> Option<Node<'a>> {
    if node.kind() != "identifier" {
        return None;
    }
    let name = text(node, source);
    let mut current = node;
    let mut left = 128usize;
    while let Some(parent) = current.parent() {
        left = left.checked_sub(1)?;
        if matches!(
            parent.kind(),
            "block" | "module" | "program" | "statement_block" | "source_file"
        ) {
            let mut earlier = current.prev_named_sibling();
            while let Some(statement) = earlier {
                left = left.checked_sub(1)?;
                earlier = statement.prev_named_sibling();
                if statement.is_extra() {
                    continue;
                }
                let mut binding = match statement.kind() {
                    "expression_statement"
                    | "lexical_declaration"
                    | "local_variable_declaration"
                    | "variable_declaration" => statement.named_child(0)?,
                    _ => statement,
                };
                if statement.kind() == "local_variable_declaration" {
                    binding = statement.child_by_field_name("declarator")?;
                }
                if matches!(
                    binding.kind(),
                    "assignment"
                        | "assignment_expression"
                        | "variable_declarator"
                        | "const_item"
                        | "let_declaration"
                ) {
                    let id = binding
                        .child_by_field_name("left")
                        .or_else(|| binding.child_by_field_name("name"))
                        .or_else(|| binding.child_by_field_name("pattern"))?;
                    if text(id, source) == name {
                        if id.kind() != "identifier" {
                            return None;
                        }
                        return binding
                            .child_by_field_name("right")
                            .or_else(|| binding.child_by_field_name("value"));
                    }
                }
                if statement.byte_range().len() > 4096
                    || text(statement, source)
                        .split(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '$'))
                        .any(|key| key == name)
                {
                    return None;
                }
            }
        }
        if matches!(
            parent.kind(),
            "function_definition"
                | "method_definition"
                | "function_declaration"
                | "method_declaration"
                | "arrow_function"
                | "lambda"
        ) {
            break;
        }
        current = parent;
    }
    None
}

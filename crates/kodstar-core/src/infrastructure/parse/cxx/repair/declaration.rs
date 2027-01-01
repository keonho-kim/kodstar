// Purpose: Recover declaration modifiers that displace a C type or declarator.
// Pattern: Validated Source Projection.
// Usage: Native repair runs on the damaged tree before repeating the grammar.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/repair/mod.rs, crates/kodstar-core/src/infrastructure/parse/cxx/macros.rs.

use super::super::tokens::{control_keyword, macro_name, statement_boundary};
use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use std::borrow::Cow;
use tree_sitter::Tree;

fn word(s: &[u8]) -> &[u8] {
    let s = s.trim_ascii_start();
    &s[..s
        .iter()
        .position(|b| !b.is_ascii_alphanumeric() && *b != b'_')
        .unwrap_or(s.len())]
}

fn type_start(s: &[u8]) -> bool {
    matches!(
        s,
        b"const"
            | b"volatile"
            | b"signed"
            | b"unsigned"
            | b"void"
            | b"int"
            | b"float"
            | b"short"
            | b"char"
            | b"long"
            | b"double"
            | b"struct"
            | b"union"
            | b"enum"
            | b"extern"
            | b"static"
            | b"inline"
    )
}

pub(super) fn project(
    tree: &Tree,
    original: &[u8],
    source: &mut Cow<'_, [u8]>,
    cancel: &Cancellation,
) -> Result<bool> {
    let mut cursor = tree.walk();
    let mut changed = false;
    loop {
        cancel.check()?;
        let node = cursor.node();
        if node.has_error() {
            if matches!(
                node.kind(),
                "type_definition"
                    | "type_descriptor"
                    | "parameter_declaration"
                    | "declaration"
                    | "function_definition"
                    | "field_declaration"
            ) && let Some(ty) = node.child_by_field_name("type")
            {
                let start = ty.start_byte();
                let spelling = &original[ty.byte_range()];
                let tail = original[ty.end_byte()..].trim_ascii_start();
                let next = word(tail);
                let after = tail[next.len()..].trim_ascii_start();
                let mut mark = None;
                // In 'annotation T name(...)', the first token often
                // becomes the type, and the real type is the error.
                if ty.kind() == "type_identifier"
                    && spelling.len() > 1
                    && !control_keyword(spelling)
                    && !type_start(spelling)
                    && statement_boundary(original, start)
                    && (type_start(next)
                        && !(matches!(next, b"const" | b"volatile")
                            && macro_name(word(after))
                            && after[word(after).len()..]
                                .trim_ascii_start()
                                .starts_with(b"*"))
                        || (!next.is_empty()
                            && (!macro_name(next) || next.ends_with(b"_T"))
                            && ty.next_named_sibling().is_some_and(|s| {
                                s.is_error() && &original[s.byte_range()] == next
                            })
                            && (!word(after).is_empty() || after.starts_with(b"*"))))
                {
                    mark = Some(start);
                } else if (macro_name(next) && !next.ends_with(b"_T")
                    || next.ends_with(b"_const")
                    || next.eq_ignore_ascii_case(b"_cdecl"))
                    && (after.starts_with(b"*") || !word(after).is_empty())
                    && (node.kind() == "type_definition"
                        || after.starts_with(b"*")
                        || ty
                            .next_named_sibling()
                            .is_some_and(|s| s.is_error() || s.is_missing())
                        || node
                            .child_by_field_name("declarator")
                            .is_some_and(|d| d.has_error()))
                {
                    mark = Some(original.len() - tail.len());
                }
                if let Some(at) = mark
                    && source[at] != super::markers::MODIFIER
                {
                    source.to_mut()[at] = super::markers::MODIFIER;
                    changed = true;
                }
            }
            // For an unnamed pointer parameter, recovery can take the
            // qualifier as a parameter name and leave just '*' as ERROR.
            if node.is_error()
                && original[node.byte_range()].starts_with(b"*")
                && let Some(arg) = node
                    .prev_named_sibling()
                    .filter(|p| p.kind() == "parameter_declaration")
                && let Some(id) = arg.child_by_field_name("declarator")
                && let Some(name) = arg
                    .child_by_field_name("declarator")
                    .filter(|d| d.kind() == "identifier")
                    .or_else(|| id.child_by_field_name("declarator"))
                && macro_name(&original[name.byte_range()])
                && original[name.end_byte()..node.start_byte()]
                    .trim_ascii()
                    .is_empty()
                && source[name.start_byte()] != super::markers::MODIFIER
            {
                source.to_mut()[name.start_byte()] = super::markers::MODIFIER;
                changed = true;
            }
            // An intermediate qualifier may also occur after a cv-qualifier
            // or between pointer levels, outside the direct type field.
            if node.is_error()
                && macro_name(&original[node.byte_range()])
                && original[node.end_byte()..]
                    .trim_ascii_start()
                    .starts_with(b"*")
                && node.parent().is_some_and(|p| {
                    matches!(
                        p.kind(),
                        "parameter_declaration"
                            | "type_descriptor"
                            | "pointer_declarator"
                            | "type_definition"
                            | "declaration"
                            | "field_declaration"
                    )
                })
                && source[node.start_byte()] != super::markers::MODIFIER
            {
                source.to_mut()[node.start_byte()] = super::markers::MODIFIER;
                changed = true;
            }
            if cursor.goto_first_child() {
                continue;
            }
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return Ok(changed);
            }
        }
    }
}

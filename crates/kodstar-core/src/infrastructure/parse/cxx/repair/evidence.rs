// Purpose: native 실패 AST에서 오류 범위·정상 선언·구조 매크로의 근거를 수집.
// Pattern: Syntax Evidence.
// Usage: native 입력 adapter가 어휘 표식 선택 전에 호출.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/repair/markers.rs, crates/kodstar-core/src/infrastructure/parse/cxx/repair/headers.rs.

use super::super::tokens::{macro_name, tail};
use super::ranges::{coalesce, contains};
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, ErrorKind, Result};
use std::ops::Range;
use tree_sitter::{Node, Tree};

#[derive(Default)]
pub(super) struct Evidence {
    pub directives: Vec<Range<usize>>,
    pub errors: Vec<Range<usize>>,
    pub types: Vec<Range<usize>>,
    pub protected: Vec<Range<usize>>,
    pub explicit: Vec<usize>,
    pub statements: Vec<usize>,
    pub structural: Vec<usize>,
    pub functions: Vec<(Range<usize>, Range<usize>)>,
    pub macros: Vec<Range<usize>>,
    pub modifiers: Vec<usize>,
    pub suffixes: Vec<usize>,
    pub qualifiers: Vec<Range<usize>>,
}

pub(super) fn collect(
    tree: &Tree,
    source: &[u8],
    limit: usize,
    cancel: &Cancellation,
) -> Result<Evidence> {
    let mut types = super::types::lexical(source, limit, cancel)?;
    let definitions = super::definitions::collect(source, limit, cancel)?;
    let mut evidence = Evidence {
        directives: definitions.directives,
        macros: definitions.names,
        ..Evidence::default()
    };
    let mut cursor = tree.root_node().walk();
    // Tree-sitter parent() searches down from the root. Keep the exact
    // cursor ancestry rather than re-traversing a whole header per call.
    let mut path = Vec::<tree_sitter::Node>::new();
    let mut steps = 0usize;
    let mut kinds = crate::infrastructure::parse::syntax::Kinds::new();
    loop {
        if steps.is_multiple_of(128) {
            cancel.check()?;
        }
        steps += 1;
        let node = cursor.node();
        let kind = kinds.get(node);
        if let Some(name) = super::types::declared(node, kind, source)
            && !contains(&evidence.directives, name.start)
        {
            types.remember(name, source);
        }
        evidence.observe(node, kind, &path, source, cancel)?;
        if (evidence.directives.len()
            + evidence.errors.len()
            + types.len()
            + evidence.protected.len()
            + evidence.explicit.len()
            + evidence.statements.len()
            + evidence.structural.len()
            + evidence.functions.len()
            + evidence.macros.len()
            + evidence.modifiers.len()
            + evidence.suffixes.len()
            + evidence.qualifiers.len())
        .saturating_mul(64)
            > limit
        {
            return Err(Error::new(
                ErrorKind::Limit,
                "native syntax repair workspace exceeded",
            ));
        }
        if cursor.goto_first_child() {
            if path.len() >= 1024 {
                return Err(Error::new(
                    ErrorKind::Limit,
                    "native syntax nesting exceeds 1024 levels",
                ));
            }
            path.push(node);
            continue;
        }
        while !cursor.goto_next_sibling() && cursor.goto_parent() {
            path.pop();
        }
        if path.is_empty() {
            break;
        }
    }
    evidence
        .protected
        .extend(evidence.directives.iter().cloned());
    evidence.protected = coalesce(evidence.protected);
    evidence.errors = coalesce(evidence.errors);
    evidence.types = types.ranges();
    Ok(evidence)
}

impl Evidence {
    fn observe(
        &mut self,
        node: Node<'_>,
        kind: &str,
        path: &[Node<'_>],
        source: &[u8],
        cancel: &Cancellation,
    ) -> Result<()> {
        let parent = path.last().copied();
        if let Some(range) = super::ranges::parsed_macro(node, kind, source) {
            remember(&mut self.protected, range);
        }
        let wrapper = if kind == "function_definition" {
            super::headers::macro_function(node, source)
        } else {
            None
        };
        if let Some(offset) = wrapper {
            self.structural.push(offset);
            remember(&mut self.errors, node.byte_range());
        }
        if kind == "type_qualifier"
            && source.get(node.start_byte()) == Some(&super::markers::MODIFIER)
        {
            self.qualifiers.push(node.byte_range());
        }
        if matches!(kind, "function_declarator" | "call_expression")
            && let Some(offset) = super::headers::function_suffix(node, source, cancel)?
        {
            self.suffixes.push(offset);
        }
        if (kind == "field_initializer" || node.is_error())
            && let Some(offset) = super::headers::initializer_modifier(node, source)
        {
            self.modifiers.push(offset);
        }
        if matches!(
            kind,
            "class_specifier" | "struct_specifier" | "function_definition"
        ) && let Some(offset) = super::headers::misplaced_declaration_macro(node, source)
        {
            self.modifiers.push(offset);
        }
        if matches!(
            kind,
            "macro_block" | "macro_statement" | "macro_declaration"
        ) && let Some(name) = node
            .child_by_field_name("name")
            .or_else(|| node.child_by_field_name("function"))
            && source.get(name.start_byte()) == Some(&b'@')
        {
            self.macros.push(name.byte_range());
        }
        if kind == "call_expression"
            && !node.has_error()
            && parent.is_some_and(|parent| !parent.has_error())
            && !path
                .iter()
                .rev()
                .take_while(|parent| {
                    !matches!(
                        parent.kind(),
                        "declaration" | "field_declaration" | "expression_statement"
                    )
                })
                .any(|parent| {
                    matches!(
                        parent.kind(),
                        "type_descriptor" | "type_definition" | "alias_declaration"
                    )
                })
        {
            remember(&mut self.protected, node.byte_range());
        }
        if matches!(kind, "preproc_def" | "preproc_function_def") {
            remember(&mut self.protected, node.byte_range());
        }
        if kind == "call_expression"
            && !node.has_error()
            && parent.is_some_and(|parent| parent.is_error())
            && let Some(name) = node
                .child_by_field_name("function")
                .filter(|name| name.kind() == "identifier")
            && tail(source, node.end_byte(), false, cancel)?
        {
            self.statements.push(name.start_byte());
        }
        if node.is_error() || node.is_missing() {
            self.damaged_syntax(node, kind, parent, source, cancel)?;
        }
        if matches!(
            kind,
            "function_definition"
                | "declaration"
                | "field_declaration"
                | "type_definition"
                | "type_descriptor"
                | "parameter_declaration"
                | "class_specifier"
                | "struct_specifier"
                | "namespace_definition"
                | "enum_specifier"
                | "template_instantiation"
                | "type_parameter_declaration"
                | "optional_type_parameter_declaration"
                | "variadic_type_parameter_declaration"
                | "enumerator"
        ) {
            self.declaration(node, kind, parent, source, wrapper.is_some());
        }
        Ok(())
    }
    fn damaged_syntax(
        &mut self,
        node: Node<'_>,
        kind: &str,
        parent: Option<Node<'_>>,
        source: &[u8],
        cancel: &Cancellation,
    ) -> Result<()> {
        let range = node.byte_range();
        let mut affected = if range.is_empty() {
            parent.map_or(range.clone(), |p| p.byte_range())
        } else {
            range.clone()
        };
        let line = memchr::memrchr(b'\n', &source[..affected.start]).unwrap_or(0);
        affected.start = memchr::memrchr(b'\n', &source[..line]).map_or(0, |n| n + 1);
        remember(&mut self.errors, affected);
        if node.is_missing()
            && kind == "::"
            && let Some(parent) = parent.filter(|p| p.kind() == "qualified_identifier")
            && let Some(scope) = parent.child_by_field_name("scope")
            && macro_name(&source[scope.byte_range()])
        {
            self.explicit.push(scope.start_byte());
        }
        if node.is_missing()
            && kind == ";"
            && let Some(parent) = parent.filter(|p| p.kind() == "declaration")
            && let Some(name) = parent.child_by_field_name("declarator")
            && name.kind() == "identifier"
            && macro_name(&source[name.byte_range()])
            && parent
                .child_by_field_name("type")
                .is_none_or(|kind| !macro_name(&source[kind.byte_range()]))
        {
            self.explicit.push(name.start_byte());
        }
        if node.is_missing()
            && kind == ";"
            && let Some(parent) = parent.filter(|p| p.kind() == "expression_statement")
            && let Some(call) = parent
                .named_child(0)
                .filter(|c| c.kind() == "call_expression")
            && let Some(name) = call
                .child_by_field_name("function")
                .filter(|n| n.kind() == "identifier")
            && source[name.start_byte()].is_ascii()
            && tail(source, call.end_byte(), false, cancel)?
        {
            self.statements.push(name.start_byte());
        }
        if macro_name(&source[range.clone()])
            && parent.is_some_and(|p| {
                matches!(
                    p.kind(),
                    "declaration"
                        | "field_declaration"
                        | "function_definition"
                        | "class_specifier"
                        | "struct_specifier"
                        | "pointer_declarator"
                )
            })
        {
            self.explicit.push(range.start);
        }

        Ok(())
    }

    fn declaration(
        &mut self,
        node: Node<'_>,
        kind: &str,
        parent: Option<Node<'_>>,
        source: &[u8],
        wrapper: bool,
    ) {
        let body = node.child_by_field_name("body");
        let intact = !node.has_error()
            || body.is_none_or(|body| {
                let mut cursor = node.walk();
                node.named_children(&mut cursor)
                    .take_while(|n| n.end_byte() <= body.start_byte())
                    .all(|n| !n.has_error())
            });
        self.modifiers.extend(
            [
                super::headers::parameter_prefix(node, parent, source),
                super::headers::parameter_suffix(node, source),
            ]
            .into_iter()
            .flatten(),
        );
        if node.has_error()
            && let Some(kind) = node.child_by_field_name("type")
            && macro_name(&source[kind.byte_range()])
            && (body.is_none() || !intact)
        {
            self.explicit.push(kind.start_byte());
            remember(&mut self.errors, kind.byte_range());
        }
        if (kind == "function_definition" && intact
            || matches!(kind, "declaration" | "field_declaration") && !node.has_error())
            && let Some(kind) = node.child_by_field_name("type")
            && node
                .child_by_field_name("declarator")
                .is_some_and(|n| n.kind() == "function_declarator")
            && let Some(name) = crate::infrastructure::parse::syntax::name_node(node)
            && macro_name(&source[name.byte_range()])
            && !contains(&self.directives, name.start_byte())
        {
            self.functions.push((name.byte_range(), kind.byte_range()));
        }
        if !wrapper {
            let incomplete_alias =
                kind == "type_descriptor" && parent.is_some_and(|parent| parent.has_error());
            if !node.has_error() && !incomplete_alias {
                remember(&mut self.protected, node.byte_range());
            } else if let Some(body) = body
                && intact
                && (kind != "function_definition"
                    || super::super::declarators::declarator(node).is_some())
            {
                remember(&mut self.protected, node.start_byte()..body.start_byte());
            }
        }
    }
}

fn remember(ranges: &mut Vec<Range<usize>>, mut range: Range<usize>) {
    while ranges
        .last()
        .is_some_and(|previous| previous.end >= range.start)
    {
        let previous = ranges.pop().expect("a range was present");
        range.start = range.start.min(previous.start);
        range.end = range.end.max(previous.end);
    }
    ranges.push(range);
}

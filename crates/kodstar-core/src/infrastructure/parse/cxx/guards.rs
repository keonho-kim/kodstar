// Purpose: C/C++ 헤더의 파일 단위 가드와 선행 pragma once를 식별한다.
// Pattern: Simple Module.
// Usage: 원래 AST와 분기별 투영에서 전체 파일에 유효한 가드만 기록한다.
// Related: crates/kodstar-core/src/infrastructure/parse/conditional/mod.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/mod.rs.

use crate::domain::diagnostics::Result;
use crate::domain::facts::{Binding, Fact};
use crate::infrastructure::parse::{Extractor, child_kind, span, text};
use tree_sitter::Node;

fn unwrapped(mut node: Node<'_>) -> Option<Node<'_>> {
    for _ in 0..32 {
        if node.kind() != "parenthesized_expression" {
            return Some(node);
        }
        node = node.named_child(0)?;
    }
    None
}

fn guard_name<'tree>(node: Node<'tree>, source: &[u8]) -> Option<Node<'tree>> {
    if node.kind() == "preproc_ifdef" {
        let mut cursor = node.walk();
        return node
            .children(&mut cursor)
            .any(|n| n.kind() == "#ifndef")
            .then(|| node.child_by_field_name("name"))
            .flatten();
    }
    let condition = unwrapped(node.child_by_field_name("condition")?)?;
    if condition.kind() != "unary_expression"
        || !condition
            .child_by_field_name("operator")
            .is_some_and(|n| text(n, source) == "!")
    {
        return None;
    }
    let argument = unwrapped(condition.child_by_field_name("argument")?)?;
    if argument.kind() != "preproc_defined" {
        return None;
    }
    child_kind(argument, &["identifier"])
}

impl Extractor<'_> {
    pub(in crate::infrastructure::parse) fn cxx_header_guard(
        &mut self,
        node: Node<'_>,
    ) -> Result<()> {
        if !self.cxx_header {
            return Ok(());
        }
        if let Some(projection) = self.projection {
            // The opening directive has been masked. The same definition
            // has the same span and condition in every projection, so the
            // fact merger emits it once.
            if node.kind() == "preproc_def"
                && !node.has_error()
                && let Some(guard) = projection.header_guard(node)
                && node
                    .child_by_field_name("name")
                    .is_some_and(|n| text(n, self.source) == guard)
            {
                let condition = projection.condition(node, self.fact_limit)?;
                return self.emit_guard(node, Some(self.bounded_text(guard)?), condition);
            }
            if node.kind() != "preproc_call" || !projection.before_conditionals(node.start_byte()) {
                return Ok(());
            }
        }
        if !matches!(node.kind(), "preproc_if" | "preproc_ifdef" | "preproc_call") {
            return Ok(());
        }
        let Some(parent) = node.parent().filter(|n| n.kind() == "translation_unit") else {
            return Ok(());
        };
        let mut cursor = parent.walk();
        if node.kind() == "preproc_call" {
            // Only a leading unconditional pragma covers the whole header.
            if node.child_by_field_name("directive").is_some_and(|d| {
                text(d, self.source).trim_start_matches('#').trim_ascii() == "pragma"
            }) && node
                .child_by_field_name("argument")
                .is_some_and(|arg| text(arg, self.source).trim_ascii() == "once")
                && parent.named_children(&mut cursor).find(|n| !n.is_extra()) == Some(node)
            {
                self.emit_guard(node, None, None)?;
            }
            return Ok(());
        }
        if node.child_by_field_name("alternative").is_some()
            || parent
                .named_children(&mut cursor)
                .any(|n| !n.is_extra() && n.id() != node.id())
        {
            return Ok(());
        }
        let Some(name) = guard_name(node, self.source) else {
            return Ok(());
        };
        let condition = node.child_by_field_name("condition");
        let mut cursor = node.walk();
        let definition = node.named_children(&mut cursor).find(|n| {
            !n.is_extra() && n.id() != name.id() && !condition.is_some_and(|c| c.id() == n.id())
        });
        if !definition.is_some_and(|n| {
            n.kind() == "preproc_def"
                && n.child_by_field_name("name")
                    .is_some_and(|n| text(n, self.source) == text(name, self.source))
        }) {
            return Ok(());
        }
        let guard = self.bounded_text(text(name, self.source))?;
        let condition = self.native_condition(node)?;
        self.emit_guard(node, Some(guard), condition)
    }

    fn emit_guard(
        &mut self,
        node: Node<'_>,
        guard: Option<String>,
        condition: Option<String>,
    ) -> Result<()> {
        (self.emit)(Fact::Binding(Binding {
            scope: 0,
            name: "@cxx-header-guard".into(),
            target: None,
            module: guard,
            imported_name: None,
            type_name: condition,
            kind: "cxx_header_guard",
            span: span(node),
        }))
    }
}

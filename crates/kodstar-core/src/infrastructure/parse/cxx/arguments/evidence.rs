// Purpose: C++ 수신자의 상수성 및 다른 파일에서 확인할 인자 타입의 근거를 추출한다.
// Pattern: Bounded Lexical Search.
// Usage: 직접 호출의 지역 타입 추론과 전역 별칭 선언을 기록할 때 사용한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/arguments.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/overloads.rs.

use super::{
    Binding, Context, Extractor, Fact, Inference, Result,
    scope::{Seek, primitive},
    span, text,
};
use tree_sitter::Node;

impl<'a> Inference<'a> {
    pub(super) fn receiver(&mut self, field: Node<'_>) -> Option<&'static str> {
        let value = field.child_by_field_name("argument")?;
        if value.kind() != "identifier"
            || text(field.child_by_field_name("operator")?, self.source) != "."
        {
            return None;
        }
        let var = self.find(value, value, Seek::Value)?;
        let ty = var.child_by_field_name("type")?;
        if ty.kind() != "type_identifier" {
            return None;
        }
        let d = var.child_by_field_name("declarator")?;
        if !matches!(d.kind(), "identifier" | "reference_declarator") {
            return None;
        }
        let mut cv = "mutable";
        for q in var
            .named_children(&mut var.walk())
            .filter(|n| n.kind() == "type_qualifier")
        {
            if text(q, self.source) != "const" {
                return None;
            }
            cv = "const";
        }
        Some(cv)
    }

    // Defer a bare type spelling to the include graph. The use must have a
    // simple local declaration, or be a possible parameter of a header.
    pub(super) fn symbolic(
        &mut self,
        call: Node<'_>,
        header: bool,
    ) -> Option<(&'a str, &'static str)> {
        let args = call.child_by_field_name("arguments")?;
        if call.kind() != "call_expression" || call.has_error() || args.named_child_count() != 1 {
            return None;
        }
        let arg = args.named_child(0)?;
        if arg.kind() != "identifier" {
            return None;
        }
        if let Some(var) = self.find(arg, arg, Seek::Value) {
            let mut d = var.child_by_field_name("declarator")?;
            if d.kind() == "init_declarator" {
                d = d.child_by_field_name("declarator")?;
            }
            let ty = var.child_by_field_name("type")?;
            if d.kind() != "identifier"
                || ty.kind() != "type_identifier"
                || ty.byte_range().len() > 256
                || self.find(ty, ty, Seek::Alias).is_some()
            {
                return None;
            }
            return Some((text(ty, self.source), "alias"));
        }
        let spelling = text(arg, self.source);
        (header
            && self.remaining > 0
            && spelling.len() <= 256
            && spelling.bytes().any(|c| c.is_ascii_uppercase())
            && !spelling.bytes().any(|c| c.is_ascii_lowercase()))
        .then_some((spelling, "macro"))
    }
}

impl Extractor<'_> {
    pub(in crate::infrastructure::parse) fn cpp_alias(
        &mut self,
        node: Node<'_>,
        context: &Context,
    ) -> Result<()> {
        if node.has_error() || context.scope != 0 || self.projection.is_some() {
            return Ok(());
        }
        let (Some(name), Some(ty)) = (
            node.child_by_field_name("name"),
            node.child_by_field_name("type"),
        ) else {
            return Ok(());
        };
        if name.byte_range().len() > 256 {
            return Ok(());
        }
        let scalar = primitive(text(ty, self.source));
        (self.emit)(Fact::Binding(Binding {
            scope: 0,
            name: format!("@cpp-alias:{}", text(name, self.source)),
            target: None,
            module: scalar.map(str::to_owned),
            imported_name: None,
            type_name: context.condition.as_deref().map(str::to_owned),
            kind: "cpp_alias",
            span: span(node),
        }))
    }
}

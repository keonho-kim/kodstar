// Purpose: 매크로 전용 인자의 정의 요구와 일반 호출의 원문 범위·인자 수 기록.
// Pattern: Syntax Adapter.
// Usage: C/C++ 참조 추출기가 호출 대상과 문자열 연결 여부를 전달한다.
// Related: crates/kodstar-core/src/infrastructure/parse/references.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/macros/requirements.rs.

use crate::domain::{
    diagnostics::Result,
    facts::{Binding, Fact},
};
use crate::infrastructure::parse::{Context, Extractor, cxx::declarators, span, text};
use tree_sitter::Node;

// Only a complete operand list with a real pointer type can be an
// external accessor. Empty operands, operators and token fragments still
// require evidence of an indexed, function-like macro definition.
fn requirement(args: Node<'_>, source: &[u8]) -> Option<&'static str> {
    if args.child_count() <= 2 {
        return None;
    }
    let mut pointer = false;
    let mut separator = false;
    let mut cursor = args.walk();
    for arg in args.children(&mut cursor) {
        if arg.is_extra() {
            continue;
        }
        match arg.kind() {
            "macro_type_argument" if text(arg, source).trim_ascii_end().ends_with('*') => {
                pointer = true;
                separator = false;
            }
            "macro_operator"
            | "macro_tag_argument"
            | "macro_type_argument"
            | "macro_empty"
            | "macro_initializer"
            | "macro_direct_init" => return Some("native_type_requirement"),
            ")" if separator => return Some("native_type_requirement"),
            "," => separator = true,
            _ => separator = false,
        }
    }
    pointer.then_some("native_pointer_requirement")
}

impl Extractor<'_> {
    // A call in a header can acquire a forwarding macro on an incremental
    // update of an earlier include. The full span distinguishes a nested
    // argument from a separate call later in the same expression.
    pub(in crate::infrastructure::parse) fn native_call_site(
        &mut self,
        node: Node<'_>,
        callee: Node<'_>,
        in_string: bool,
        context: &Context,
    ) -> Result<()> {
        if node.has_error() {
            return Ok(());
        }
        let Some(args) = node.child_by_field_name("arguments") else {
            return Ok(());
        };
        let required = requirement(args, self.source).or_else(|| {
            (callee.kind() == "macro_callee" || in_string).then_some("native_type_requirement")
        });
        if let Some(kind) = required {
            let leaf = match callee.kind() {
                "field_expression" => callee.child_by_field_name("field").unwrap_or(callee),
                "qualified_identifier" => declarators::leaf(callee),
                _ => callee,
            };
            // A computed callee cannot be a function-like macro. Do not
            // store an arbitrary source expression as the missing name.
            let name = match leaf.kind() {
                "identifier" | "field_identifier" | "macro_callee" => text(leaf, self.source),
                _ => "<computed>",
            };
            self.macro_binding(leaf, name, kind, None, context)?;
        }
        if !matches!(callee.kind(), "identifier" | "macro_callee") || !self.native_directives {
            return Ok(());
        }
        let count = args.named_child_count();
        let arity = (count <= 32 && args.child_count() as usize == (2 * count + 1).max(2))
            .then(|| count.to_string());
        let name = self.bounded_text(text(callee, self.source))?;
        (self.emit)(Fact::Binding(Binding {
            scope: context.scope,
            name: "@native-call".into(),
            target: None,
            module: arity,
            imported_name: Some(name),
            type_name: None,
            kind: "native_call",
            span: span(node),
        }))
    }
}

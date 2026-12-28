// Purpose: C++ 멤버 이름을 새로 도입하지 않는 수식어와 무명 템플릿 인자 판별.
// Pattern: Structural verification.
// Usage: 정의와 호출 위치에서 동일한 역할을 기록하고 원문은 저장하지 않는다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/macros.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/macros/members.rs.

use super::wrappers::identifier;
use crate::infrastructure::parse::text;
use tree_sitter::Node;

pub(super) fn site(node: Node<'_>, source: &[u8]) -> Option<&'static str> {
    match node.kind() {
        "type_qualifier" => Some("member-specifier"),
        "macro_decorator" if node.parent()?.kind() == "template_parameter_list" => {
            let args = text(node.child_by_field_name("arguments")?, source);
            (args.len() <= 4096 && !args.contains([';', '{', '}', '#']))
                .then_some("unnamed-constraint")
        }
        _ => None,
    }
}

pub(super) fn definition(node: Node<'_>, source: &[u8]) -> Option<&'static str> {
    if node.has_error() || node.byte_range().len() > 4096 {
        return None;
    }
    let body = node
        .child_by_field_name("value")
        .map(|n| text(n, source).trim_ascii())
        .unwrap_or("");
    if node.kind() == "preproc_def" {
        return matches!(body, "" | "inline" | "constexpr" | "consteval")
            .then_some("member-specifier");
    }
    if text(node.child_by_field_name("parameters")?, source).trim_ascii() != "(...)" {
        return None;
    }
    if body.is_empty() {
        return Some("unnamed-constraint");
    }
    // Only the predicate varies. The resulting non-type template
    // parameter has no declarator and therefore cannot shadow a member.
    let (path, tail) = body.split_once('<')?;
    if !path.trim_ascii().split("::").all(identifier) {
        return None;
    }
    let tail = tail
        .strip_prefix("(__VA_ARGS__)")?
        .trim_ascii()
        .strip_prefix(',')?
        .trim_ascii();
    let (ty, initial) = tail.split_once('>')?;
    (matches!(ty.trim_ascii(), "int" | "bool")
        && matches!(
            initial.trim_ascii().strip_prefix('=')?.trim_ascii(),
            "0" | "true" | "false"
        ))
    .then_some("unnamed-constraint")
}

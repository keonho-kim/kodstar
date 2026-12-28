// Purpose: 매크로의 직접 식별자 별칭과 인자 순서를 보존하는 단일 호출만 판별한다.
// Pattern: Conservative Recognition.
// Usage: macro_binding이 정의 노드에서 원문을 빌려 대상 이름과 함수형 매개변수 수를 얻는다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/macros.rs, crates/kodstar-core/src/infrastructure/parse/cxx/macros/wrappers.rs.

use super::wrappers::identifier;
use crate::infrastructure::parse::text;
use tree_sitter::Node;

/// None arity is an object-like alias. Some(0) requires a call with no arguments.
pub(super) fn target<'a>(node: Node<'_>, source: &'a [u8]) -> Option<(&'a str, Option<usize>)> {
    if node.has_error() || node.end_byte() - node.start_byte() > 4096 {
        return None;
    }
    let name = text(node.child_by_field_name("name")?, source);
    let body = text(node.child_by_field_name("value")?, source).trim_ascii();
    let (callee, arity) = match node.kind() {
        "preproc_def" => (body, None),
        "preproc_function_def" => {
            let params = text(node.child_by_field_name("parameters")?, source);
            let formals = parenthesized(params)?;
            // (name)(x) deliberately bypasses the function-like macro name.
            if let Some(args) = body
                .strip_prefix('(')
                .and_then(|v| v.strip_prefix(name))
                .and_then(|v| v.strip_prefix(')'))
                .and_then(|v| parenthesized(v.trim_ascii_start()))
            {
                return Some((name, Some(forwarded(formals, args, name)?)));
            }
            let (callee, args) = body.split_once('(')?;
            let callee = callee.trim_ascii();
            let args = args.strip_suffix(')')?.trim_ascii();
            (callee, Some(forwarded(formals, args, callee)?))
        }
        _ => return None,
    };
    if callee == name || callee.len() > 256 || !identifier(callee) || operator_or_cast(callee) {
        return None;
    }
    Some((callee, arity))
}

fn parenthesized(value: &str) -> Option<&str> {
    Some(value.strip_prefix('(')?.strip_suffix(')')?.trim_ascii())
}

fn forwarded(formals: &str, args: &str, callee: &str) -> Option<usize> {
    if formals.is_empty() {
        return args.is_empty().then_some(0);
    }
    // At most 32 identifiers are compared. No expansion or expression parsing
    // occurs, and even a parameter used as the callee fails closed.
    let mut seen = [""; 32];
    let mut count = 0;
    let mut args = args.split(',');
    for formal in formals.split(',').map(str::trim_ascii) {
        if count == seen.len()
            || formal == callee
            || !identifier(formal)
            || seen[..count].contains(&formal)
        {
            return None;
        }
        let value = args.next()?.trim_ascii();
        if value != formal && parenthesized(value) != Some(formal) {
            return None;
        }
        seen[count] = formal;
        count += 1;
    }
    args.next().is_none().then_some(count)
}

// In preprocessor replacement text the grammar has no separate node kind
// for a type conversion or operator whose spelling resembles a function.
fn operator_or_cast(name: &str) -> bool {
    matches!(
        name,
        "sizeof"
            | "alignof"
            | "_Alignof"
            | "decltype"
            | "typeid"
            | "noexcept"
            | "static_assert"
            | "_Static_assert"
            | "return"
            | "throw"
            | "new"
            | "delete"
            | "if"
            | "while"
            | "for"
            | "switch"
            | "catch"
            | "defined"
            | "int"
            | "bool"
            | "_Bool"
            | "char"
            | "wchar_t"
            | "char8_t"
            | "char16_t"
            | "char32_t"
            | "float"
            | "double"
            | "signed"
            | "unsigned"
            | "short"
            | "long"
            | "void"
    )
}

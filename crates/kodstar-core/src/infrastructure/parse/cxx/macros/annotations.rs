// Purpose: C/C++ 선언 이름을 새로 도입하지 않는 수식어와 무명 템플릿 인자 판별.
// Pattern: Structural verification.
// Usage: 정의와 호출 위치에서 동일한 역할을 기록하고 원문은 저장하지 않는다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/macros.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/macros/members.rs.

use super::wrappers::identifier;
use crate::infrastructure::parse::text;
use tree_sitter::Node;

pub(super) fn site(node: Node<'_>, source: &[u8]) -> Option<&'static str> {
    match node.kind() {
        "type_qualifier" => Some("member-specifier"),
        "macro_group" => Some("group-open"),
        "macro_enumerator" | "macro_enum_gap" => Some("enum-items"),
        "macro_initializer_value" => Some("array-value"),
        "macro_literal_type" => Some("literal-type"),
        "macro_field_type" => Some("field-type"),
        "macro_signature" => Some("prototype-wrapper"),
        "macro_statement" | "macro_declaration"
            if super::wrappers::block_parent(node)
                .is_some_and(|p| matches!(p.kind(), "translation_unit" | "declaration_list"))
                && node.child_by_field_name("arguments").is_some() =>
        {
            Some("outer")
        }
        "macro_declaration" | "macro_statement"
            if super::wrappers::block_parent(node)?.kind() == "field_declaration_list"
                && node.child_by_field_name("arguments").is_some() =>
        {
            Some("fields")
        }
        "macro_declaration" | "macro_statement"
            if node.child_by_field_name("arguments").is_none() =>
        {
            Some("bare-token")
        }
        "macro_statement" if node.child_by_field_name("arguments").is_some() => {
            // Only the immediately enclosing switch body permits case labels.
            let parent = super::wrappers::block_parent(node)?;
            if parent.kind() == "case_statement"
                || parent.kind() == "compound_statement"
                    && parent
                        .parent()
                        .is_some_and(|p| p.kind() == "switch_statement")
            {
                return Some("switch-items");
            }
            Some("statement-call")
        }
        "macro_block" if node.child_by_field_name("arguments").is_none() => Some("block-control"),
        "macro_block"
            if super::wrappers::block_parent(node)
                .is_some_and(|n| matches!(n.kind(), "translation_unit" | "declaration_list")) =>
        {
            Some("function-block")
        }
        "macro_block"
            if source[node.end_byte()..]
                .trim_ascii_start()
                .starts_with(b";") =>
        {
            Some("terminated-block")
        }
        "macro_block" | "macro_control" => Some("statement-block"),
        "macro_suffix" if node.child_by_field_name("arguments").is_none() => {
            Some("member-specifier")
        }
        "macro_suffix" | "macro_decorator"
            if node.parent()?.kind() != "template_parameter_list" =>
        {
            let args = text(node.child_by_field_name("arguments")?, source).trim_ascii();
            let (a, b) = args.strip_prefix('(')?.strip_suffix(')')?.split_once(',')?;
            [a, b]
                .iter()
                .all(|n| n.trim_ascii().parse::<u16>().is_ok())
                .then_some("format-attribute")
        }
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
        return match body {
            "try" | "catch (...)" | "if ((true))" | "if ((false))" => Some("block-control"),
            _ => specifiers(body),
        };
    }
    let parameters = text(node.child_by_field_name("parameters")?, source).trim_ascii();
    let argument = parameters
        .strip_prefix('(')?
        .strip_suffix(')')?
        .trim_ascii();
    if identifier(argument)
        && (argument == body
            || body
                .strip_prefix('(')
                .and_then(|s| s.strip_suffix(')'))
                .is_some_and(|s| s.trim_ascii() == argument))
    {
        return Some("literal-type");
    }
    if let Some((first, second)) = argument.split_once(',') {
        let a = first.trim_ascii();
        let b = second.trim_ascii();
        if !identifier(a) || !identifier(b) || a == b {
            return None;
        }
        if body.is_empty() {
            return Some("format-attribute");
        }
        let format = body
            .strip_prefix("__attribute__")?
            .trim_ascii_start()
            .strip_prefix("((format(")?
            .strip_suffix(")))")?;
        let mut parts = format.split(',').map(str::trim_ascii);
        return (matches!(
            parts.next()?,
            "gnu_printf" | "__printf__" | "printf" | "scanf" | "__scanf__" | "gnu_scanf"
        ) && parts.next()? == a
            && parts.next()? == b
            && parts.next().is_none())
        .then_some("format-attribute");
    }
    if parameters != "(...)" {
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

// The replacement is a sequence of complete specifiers, never a substring
// search. Unknown identifiers can be aliases or inject a declaration.
// Preserve linkage-sensitive and potentially conflicting alternatives.
pub(in crate::infrastructure::parse::cxx) fn specifiers(body: &str) -> Option<&'static str> {
    let mut rest = body;
    let mut role = "member-specifier";
    while !rest.is_empty() {
        if rest.starts_with("//") {
            break;
        }
        if let Some(comment) = rest.strip_prefix("/*") {
            rest = comment.split_once("*/")?.1.trim_ascii_start();
            continue;
        }
        if let Some(attribute) = rest.strip_prefix("[[") {
            let (name, tail) = attribute.split_once("]]")?;
            if !matches!(
                name.trim_ascii(),
                "maybe_unused"
                    | "nodiscard"
                    | "noreturn"
                    | "deprecated"
                    | "no_unique_address"
                    | "msvc::no_unique_address"
                    | "lifetimebound"
                    | "clang::lifetimebound"
                    | "msvc::lifetimebound"
            ) {
                return None;
            }
            rest = tail.trim_ascii_start();
            continue;
        }
        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        let word = &rest[..end];
        rest = rest[end..].trim_ascii_start();
        match word {
            "inline" | "constexpr" | "consteval" | "constinit" | "noexcept" | "__forceinline"
            | "__inline" | "__inline__" | "__global" => {}
            "static" | "extern" | "thread_local" | "_Thread_local" | "__thread" | "volatile"
            | "const" | "restrict" | "__restrict" | "__restrict__" => role = "linkage-specifier",
            "__declspec" | "__attribute__" => {
                let (attribute, tail) = if word == "__declspec" {
                    rest.strip_prefix('(')?.split_once(')')?
                } else {
                    // Visibility has one nested argument list.
                    let inner = rest.strip_prefix("((")?;
                    if inner.starts_with("visibility") {
                        let end = inner.find(')')? + 1;
                        (&inner[..end], inner[end..].strip_prefix("))")?)
                    } else {
                        inner.split_once("))")?
                    }
                };
                let name = attribute.trim_ascii();
                if !matches!(
                    name,
                    "dllexport"
                        | "dllimport"
                        | "thread"
                        | "always_inline"
                        | "__always_inline__"
                        | "noinline"
                        | "unused"
                        | "warn_unused_result"
                        | "noreturn"
                        | "deprecated"
                        | "visibility(\"default\")"
                        | "visibility(\"hidden\")"
                ) {
                    return None;
                }
                rest = tail.trim_ascii_start();
            }
            _ => return None,
        }
    }
    Some(role)
}

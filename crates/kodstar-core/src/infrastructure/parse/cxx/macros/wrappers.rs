// Purpose: 함수 이름이 매개변수 하나로 직접 주어지는 선언 래퍼를 식별한다.
// Pattern: Conservative Recognition.
// Usage: C/C++ 선언 추출기가 미확정 래퍼의 이름을 찾는다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/declarations.rs, crates/kodstar-core/src/infrastructure/parse/cxx/macros.rs.

use crate::infrastructure::parse::text;
use tree_sitter::Node;

pub(in crate::infrastructure::parse::cxx) fn identifier(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

// A preprocessor branch does not introduce a C++ lexical scope.
pub(in super::super) fn block_parent(node: Node<'_>) -> Option<Node<'_>> {
    let mut parent = node.parent()?;
    while matches!(
        parent.kind(),
        "preproc_if" | "preproc_ifdef" | "preproc_else" | "preproc_elif"
    ) {
        parent = parent.parent()?;
    }
    Some(parent)
}

pub(in super::super) fn block_argument<'a>(node: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    if node.kind() != "macro_block"
        || node.has_error()
        || block_parent(node)?.kind() != "translation_unit"
    {
        return None;
    }
    let arg = text(node.child_by_field_name("arguments")?, source);
    let arg = arg.strip_prefix('(')?.strip_suffix(')')?.trim_ascii();
    (arg.len() <= 256 && identifier(arg)).then_some(arg)
}

pub(super) fn primitive(value: &str) -> bool {
    matches!(value, "int" | "void" | "bool" | "float" | "double" | "char")
}

// Keep the wrapper structural. Never tokenize a replacement as source or
// guess a pasted, stringified, variadic or nested expansion.
pub(in super::super) fn function<'a>(node: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    if !matches!(node.kind(), "macro_statement" | "macro_declaration")
        || node.has_error()
        || node.parent()?.kind() != "translation_unit"
    {
        return None;
    }
    let name = text(node.child_by_field_name("name")?, source);
    let args = text(node.child_by_field_name("arguments")?, source);
    if name.len() > 256 || args.len() > 4096 {
        return None;
    }
    let mut prior = node;
    for _ in 0..64 {
        prior = prior.prev_named_sibling()?;
        match prior.kind() {
            "comment" => continue,
            "macro_statement" | "macro_declaration"
                if text(prior.child_by_field_name("name")?, source) == name =>
            {
                continue;
            }
            "preproc_function_def" => break,
            _ => return None,
        }
    }
    if prior.kind() != "preproc_function_def"
        || text(prior.child_by_field_name("name")?, source) != name
    {
        return None;
    }
    let params = text(prior.child_by_field_name("parameters")?, source);
    let body = text(prior.child_by_field_name("value")?, source);
    if params.len() > 4096 || body.len() > 4096 || body.contains(['#', '\\']) {
        return None;
    }
    let (head, tail) = body.split_once('(')?;
    let mut tokens = head.split_ascii_whitespace().rev();
    let declared = tokens.next()?;
    let ty = tokens.next()?;
    if !tokens.all(|t| matches!(t, "static" | "inline" | "extern")) {
        return None;
    }
    let (parameters, block) = tail.split_once(')')?;
    let block = block.trim_ascii();
    if parameters.contains('(')
        || !block.starts_with('{')
        || !block.ends_with('}')
        || block[1..block.len() - 1].contains(['{', '}'])
    {
        return None;
    }
    let mut arguments = args.strip_prefix('(')?.strip_suffix(')')?.split(',');
    let formals = params.strip_prefix('(')?.strip_suffix(')')?.split(',');
    let mut result = None;
    let mut returns = ty;
    for formal in formals {
        let formal = formal.trim_ascii();
        let value = arguments.next()?.trim_ascii();
        if !identifier(formal)
            || value.is_empty()
            || !(identifier(value) || value.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
        if formal == declared {
            if result.is_some() || !identifier(value) || primitive(value) {
                return None;
            }
            result = Some(value);
        }
        if formal == ty {
            returns = value;
        }
    }
    if arguments.next().is_some() || !primitive(returns) {
        return None;
    }
    result
}

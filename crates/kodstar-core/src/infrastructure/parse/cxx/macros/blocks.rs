// Purpose: 기존 선언을 가리지 않는 C 매크로 블록의 여는 토큰과 닫는 토큰을 구별한다.
// Pattern: Structural Recognition.
// Usage: 단순 블록 매크로를 추출할 때 대체문이나 레이블을 저장하지 않고 경계만 반환한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/macros/proofs.rs.

use super::wrappers::identifier;
use crate::infrastructure::parse::{cxx::tokens::token_end, text};
use tree_sitter::Node;

pub(super) fn boundary(node: Node<'_>, source: &[u8]) -> Option<&'static str> {
    if node.has_error() || node.byte_range().len() > 4096 {
        return None;
    }
    let value = text(node.child_by_field_name("value")?, source).trim_ascii();
    if !value.contains(['{', '}']) {
        return None;
    }
    let formal = match node.child_by_field_name("parameters") {
        Some(p) => {
            let name = text(p, source)
                .strip_prefix('(')?
                .strip_suffix(')')?
                .trim_ascii();
            if !identifier(name) {
                return None;
            }
            Some(name)
        }
        None => None,
    };
    let mut tokens = Vec::new();
    let mut rest = value;
    while !rest.is_empty() {
        if tokens.len() >= 32 {
            return None;
        }
        let end = if rest.starts_with("/*") {
            let end = token_end(rest.as_bytes(), 0)?;
            if !rest[..end].ends_with("*/") {
                return None;
            }
            rest = rest[end..].trim_ascii_start();
            continue;
        } else if rest.starts_with('"') {
            let end = token_end(rest.as_bytes(), 0)?;
            if end < 2 || !rest[..end].ends_with('"') {
                return None;
            }
            tokens.push("literal");
            rest = rest[end..].trim_ascii_start();
            continue;
        } else if let Some(line) = rest
            .strip_prefix("\\\n")
            .or_else(|| rest.strip_prefix("\\\r\n"))
        {
            rest = line.trim_ascii_start();
            continue;
        } else if rest.starts_with(['(', ')', ';', ':', '{', '}']) {
            1
        } else {
            let end = rest
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(rest.len());
            if !identifier(&rest[..end]) {
                return None;
            }
            end
        };
        tokens.push(&rest[..end]);
        rest = rest[end..].trim_ascii_start();
    }
    let mut parts = tokens.as_slice();
    // Discarded parameters are expressions, not declarations.
    while let ["(", "void", ")", arg, ";", tail @ ..] = parts {
        if !identifier(arg) {
            return None;
        }
        parts = tail;
    }
    if let ["if", "(", predicate, ")", "{", body @ .., "}", "{"] = parts {
        if formal == Some(predicate) && terminating_statements(body, None) {
            return Some("scope-open");
        }
        return None;
    }
    match parts {
        ["{"] if formal.is_none() => Some("scope-open"),
        ["}"] if formal.is_none() => Some("scope-close"),
        ["}", tail @ ..] if terminating_statements(tail, formal) => Some("scope-close"),
        ["goto", jump, ";", "}", label, ":", tail @ ..]
            if jump == label && identifier(label) && terminating_statements(tail, formal) =>
        {
            Some("scope-close")
        }
        _ => None,
    }
}

// Accept only a complete sequence of calls followed by a simple return.
// Do not infer a boundary through a second block, a declaration or a paste.
fn terminating_statements(mut parts: &[&str], mut formal: Option<&str>) -> bool {
    loop {
        match parts {
            ["(", argument, ")", ";", tail @ ..] if formal == Some(argument) => {
                formal = None;
                parts = tail
            }
            [name, "(", argument, ")", ";", tail @ ..]
                if identifier(name) && identifier(argument) =>
            {
                parts = tail
            }
            ["return", ";"] => return formal.is_none(),
            ["return", value, ";"] => return formal.is_none() && identifier(value),
            ["return", "(", ty, ")", value, ";"] => {
                return formal.is_none() && identifier(ty) && identifier(value);
            }
            _ => return false,
        }
    }
}

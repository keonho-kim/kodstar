// Purpose: 매크로 보정에서 보호할 실제 타입 선언 이름의 근거 수집.
// Pattern: Syntax Evidence.
// Usage: native evidence가 어휘·AST 선언을 모으고 marker 선택기가 소비.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/repair/evidence.rs, crates/kodstar-core/src/infrastructure/parse/cxx/tokens.rs.

use super::super::tokens::{call_end, directive_end, macro_name, token_end};
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, ErrorKind, Result};
use std::collections::HashMap;
use std::ops::Range;
use tree_sitter::Node;

// Preserve the first source range for each spelling. The spelling can
// change after a marker edit, so the map never crosses a parse boundary.
#[derive(Default)]
pub(super) struct Names<'a>(HashMap<&'a [u8], usize>);

impl<'a> Names<'a> {
    pub(super) fn remember(&mut self, range: Range<usize>, source: &'a [u8]) {
        self.0.entry(&source[range.clone()]).or_insert(range.start);
    }
    pub(super) fn len(&self) -> usize {
        self.0.len()
    }
    pub(super) fn ranges(self) -> Vec<Range<usize>> {
        self.0
            .into_iter()
            .map(|(name, start)| start..start + name.len())
            .collect()
    }
}

pub(super) fn lexical<'a>(
    source: &'a [u8],
    limit: usize,
    cancel: &Cancellation,
) -> Result<Names<'a>> {
    let mut types = Names::default();
    let mut at = 0;
    let mut next_check = 0;
    while at < source.len() {
        if at >= next_check {
            cancel.check()?;
            next_check = at + 1024;
        }
        if let Some(end) = directive_end(source, at).or_else(|| token_end(source, at)) {
            at = end;
            continue;
        }
        if !source[at].is_ascii_alphabetic() && source[at] != b'_' {
            at += 1;
            continue;
        }
        let start = at;
        at = word_end(source, at);
        let keyword = &source[start..at];
        if !matches!(
            keyword,
            b"typename" | b"class" | b"struct" | b"enum" | b"using"
        ) {
            continue;
        }
        let mut name = at;
        while source.get(name).is_some_and(u8::is_ascii_whitespace) {
            name += 1;
        }
        if source.get(name..name.saturating_add(3)) == Some(b"...") {
            name += 3;
        }
        while source.get(name).is_some_and(u8::is_ascii_whitespace) {
            name += 1;
        }
        let mut end = word_end(source, name);
        if matches!(keyword, b"class" | b"struct" | b"enum") {
            while macro_name(&source[name..end]) {
                let Some(after) = call_end(source, end, cancel)? else {
                    break;
                };
                let next = source.len() - source[after..].trim_ascii_start().len();
                let next_end = word_end(source, next);
                if next_end == next || &source[next..next_end] == b"final" {
                    break;
                }
                let following = source[next_end..].trim_ascii_start();
                if !source[end..].trim_ascii_start().starts_with(b"(")
                    && !following.first().is_some_and(|byte| b"{:<".contains(byte))
                    && !following.starts_with(b"final")
                {
                    break;
                }
                name = next;
                end = next_end;
            }
        }
        if end == name {
            continue;
        }
        let rest = source[end..].trim_ascii_start();
        if rest.starts_with(b"(") || keyword == b"using" && !rest.starts_with(b"=") {
            continue;
        }
        if rest
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
            && !rest.starts_with(b"final")
        {
            continue;
        }
        types.remember(name..end, source);
        if types.len().saturating_mul(64) > limit {
            return Err(Error::new(
                ErrorKind::Limit,
                "native type names exceeded their byte budget",
            ));
        }
    }
    Ok(types)
}

pub(super) fn declared(node: Node<'_>, kind: &str, source: &[u8]) -> Option<Range<usize>> {
    if matches!(
        kind,
        "parameter_declaration" | "optional_parameter_declaration"
    ) && !node.has_error()
        && node.child_by_field_name("declarator").is_some()
        && let Some(name) = crate::infrastructure::parse::syntax::name_node(node)
        && name.kind() == "identifier"
        && macro_name(&source[name.byte_range()])
    {
        return Some(name.byte_range());
    }
    if kind == "type_definition" && node.has_error() {
        return None;
    }
    if !matches!(
        kind,
        "type_parameter_declaration"
            | "optional_type_parameter_declaration"
            | "variadic_type_parameter_declaration"
            | "class_specifier"
            | "struct_specifier"
            | "enum_specifier"
            | "alias_declaration"
            | "type_definition"
    ) {
        return None;
    }
    if super::headers::misplaced_declaration_macro(node, source).is_some() {
        return None;
    }
    let name = crate::infrastructure::parse::syntax::name_node(node)?;
    if matches!(kind, "class_specifier" | "struct_specifier")
        && source[name.end_byte()..]
            .trim_ascii_start()
            .first()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
    {
        return None;
    }
    Some(name.byte_range())
}

fn word_end(source: &[u8], mut at: usize) -> usize {
    while source
        .get(at)
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        at += 1;
    }
    at
}

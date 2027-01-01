// Purpose: Go new 표현식과 TypeScript 연속 호출 시그니처의 모호한 토큰만 보정한다.
// Pattern: Validated Source Projection.
// Usage: 최초 트리 오류가 있을 때만 입력을 빌려 원본 위치를 유지한 후보를 검증한다.
// Related: crates/kodstar-core/src/infrastructure/parse/input/mod.rs, crates/kodstar-core/src/infrastructure/parse/input/typescript.rs.

use crate::domain::{cancellation::Cancellation, diagnostics::Result, languages::Language};
use tree_sitter::Tree;

pub(super) fn prepare(
    language: Language,
    tree: &Tree,
    source: &[u8],
    cancel: &Cancellation,
) -> Result<Option<Vec<u8>>> {
    let mut bytes = None;
    if language == Language::Go {
        // The Go grammar special-cases new(T) as a type conversion. Relex only
        // damaged calls as ordinary calls. Extraction still reads the real name.
        let mut cursor = tree.walk();
        loop {
            cancel.check()?;
            let n = cursor.node();
            // One bad special_argument_list can swallow later calls.
            // Inspect lexical leaves, including those in recovery regions.
            if n.child_count() == 0
                && &source[n.byte_range()] == b"new"
                && matches!(n.kind(), "identifier" | "new")
                && source[n.end_byte()..].trim_ascii_start().starts_with(b"(")
                // A valid type-only argument (e.g. []T) is not an expression.
                && !n.parent().is_some_and(|call| call.kind()=="call_expression" && !call.has_error())
                && !n.prev_sibling().is_some_and(|p| p.kind() == ".")
            {
                bytes.get_or_insert_with(|| source.to_vec())[n.start_byte()] = b'_';
            }
            if cursor.goto_first_child() {
                continue;
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    return Ok(bytes);
                }
            }
        }
    }
    let mut offset = 0;
    let mut previous = None;
    for line in source.split_inclusive(|b| *b == b'\n') {
        cancel.check()?;
        let content = line.trim_ascii();
        if content.starts_with(b"<")
            && previous.is_some_and(|b| !matches!(b, b'{' | b';' | b',' | b'=' | b'('))
            && matches!(line.first(), Some(b' ' | b'\t'))
        {
            bytes.get_or_insert_with(|| source.to_vec())[offset] = b';';
        }
        if !content.is_empty() {
            previous = if content.ends_with(b"=>") {
                None
            } else {
                content.last().copied()
            }
        }
        offset += line.len();
    }
    Ok(bytes)
}

pub(super) fn valid(
    language: Language,
    tree: &Tree,
    source: &[u8],
    edited: &[u8],
    cancel: &Cancellation,
) -> Result<bool> {
    let root = tree.root_node();
    if root.has_error() {
        return Ok(false);
    }
    for (i, (a, b)) in source.iter().zip(edited).enumerate() {
        if i.is_multiple_of(4096) {
            cancel.check()?;
        }
        if a == b {
            continue;
        }
        let Some(token) = root.descendant_for_byte_range(i, i + 1) else {
            return Ok(false);
        };
        let Some(parent) = token.parent() else {
            return Ok(false);
        };
        if language == Language::Go {
            if token.kind() != "identifier"
                || token.byte_range() != (i..i + 3)
                || parent.kind() != "call_expression"
                || !parent
                    .child_by_field_name("arguments")
                    .is_some_and(|args| args.named_child_count() == 1)
            {
                return Ok(false);
            }
        } else if token.kind() != ";"
            || !matches!(parent.kind(), "interface_body" | "object_type")
            || !token
                .next_named_sibling()
                .is_some_and(|n| n.kind() == "call_signature")
        {
            return Ok(false);
        }
    }
    Ok(true)
}

// Purpose: Swift 편집기 표식과 비어 있는 분기, 파일 끝의 누락된 괄호를 한 구문 트리에 격리한다.
// Pattern: Validated Source Projection.
// Usage: 정상 파싱에 실패했을 때만 원래 위치와 후보 제한을 유지해 추출한다.
// Related: crates/kodstar-core/src/infrastructure/parse/extraction.rs, crates/kodstar-core/src/infrastructure/parse/recovery.rs.

use super::super::{ParseSession, file_root, span, walk};
use crate::{
    Cancellation,
    domain::{
        diagnostics::{Gap, Result, SourceNote},
        facts::{Binding, Fact, append},
        source::SourceSpan,
    },
};
use tree_sitter::{Node, Tree};

fn inside(mut node: Node<'_>, kind: &str) -> bool {
    loop {
        if node.kind().contains("comment")
            || node.kind().contains("string")
            || node.kind().contains("regex")
        {
            return false;
        }
        if node.kind() == kind {
            return true;
        }
        let Some(parent) = node.parent() else {
            return false;
        };
        node = parent;
    }
}

pub(in crate::infrastructure::parse) fn recover(
    session: &mut ParseSession,
    input: walk::Input<'_>,
    tree: &Tree,
    grammar: &tree_sitter::Language,
    cancel: &Cancellation,
    emit: &mut dyn FnMut(Fact) -> Result<()>,
) -> Result<bool> {
    let source = input.source;
    let mut offsets = Vec::new();
    let mut projected = None;
    let mut reason = Gap::Editor;
    let mut start = 0;
    let root = tree.root_node();
    for line in source.split_inclusive(|b| *b == b'\n') {
        cancel.check()?;
        let raw = line.trim_ascii();
        let next = start + line.len();
        let offset = next - line.trim_ascii_start().len();
        start = next;
        if offsets.len() >= 64 {
            return Ok(false);
        }
        if !(raw.starts_with(b"case ") || raw.starts_with(b"default:")) || !raw.ends_with(b":") {
            continue;
        }
        let tail = source[next..].trim_ascii_start();
        if !(tail.starts_with(b"case ") || tail.starts_with(b"default:") || tail.starts_with(b"}"))
        {
            continue;
        }
        if !root
            .descendant_for_byte_range(offset, offset + 1)
            .is_some_and(|node| inside(node, "switch_statement"))
        {
            continue;
        }
        // An empty tuple has no declaration or executable callee. Place it
        // in existing indentation to keep every source byte and line stable.
        let limit = source.len() - tail.len();
        if let Some(pad) = source[next..limit].windows(2).position(|w| w == b"  ") {
            let at = next + pad;
            let view = projected.get_or_insert_with(|| source.to_vec());
            view[at..at + 2].copy_from_slice(b"()");
            offsets.push(at);
            reason = Gap::EmptyCase;
        }
    }
    let mut pos = 0;
    while let Some(i) = memchr::memchr2(b'<', 0xe2, &source[pos..]) {
        cancel.check()?;
        let at = pos + i;
        pos = at + 1;
        let rest = &source[at..];
        let Some(node) = root.descendant_for_byte_range(at, at + 1) else {
            continue;
        };
        let hole = rest.starts_with(b"<#");
        let end = if hole {
            let Some(n) = memchr::memmem::find(&rest[..rest.len().min(512)], b"#>") else {
                continue;
            };
            if rest[..n].contains(&b'\n') {
                continue;
            }
            at + n + 2
        } else if rest.starts_with("…".as_bytes()) {
            at + 3
        } else if inside(node, "constructor_expression") {
            // A bare generic type in a call slot may be a documentation
            // placeholder. Never turn it into a synthetic constructor call.
            let Some(n) = memchr::memmem::find(&rest[..rest.len().min(128)], b"?>)") else {
                continue;
            };
            if !rest[1..n]
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
            {
                continue;
            }
            at + n + 2
        } else {
            continue;
        };
        if !inside(node, "value_arguments") || !source[end..].trim_ascii_start().starts_with(b")") {
            continue;
        }
        let prefix = source[..at].trim_ascii_end();
        let value = prefix.ends_with(b":") || prefix.ends_with(b",");
        let path = prefix
            .rsplit(|b| *b == b'(' || *b == b'\n')
            .next()
            .is_some_and(|s| s.trim_ascii_start().starts_with(b"\\."));
        if (hole || rest[0] != b'<') && !value && !prefix.ends_with(b"(") && !path {
            continue;
        }
        if offsets.len() >= 64 {
            return Ok(false);
        }
        let view = &mut projected.get_or_insert_with(|| source.to_vec())[at..end];
        view.fill(b' ');
        if value {
            view[..2].copy_from_slice(b"()");
        }
        offsets.push(at);
        pos = end;
    }
    if projected.is_none()
        && super::super::recovery::first_error(tree)
            .is_some_and(|s| s.start_byte == source.len() && s.end_byte == source.len())
    {
        let mut candidate = source.to_vec();
        candidate.push(b'}');
        projected = Some(candidate);
        reason = Gap::MissingCloser;
        offsets.push(source.len());
    }
    let Some(bytes) = projected else {
        return Ok(false);
    };
    let candidate = session.parse_candidate(grammar, input.path, &bytes, cancel)?;
    if candidate.root_node().has_error() {
        return Ok(false);
    }
    session.record_partial(tree);
    session.notes.push(SourceNote::Incomplete(reason));
    file_root(input.path, source, emit)?;
    let mut scopes = Vec::new();
    for offset in offsets {
        let Some(mut node) = candidate
            .root_node()
            .descendant_for_byte_range(offset, offset + 1)
        else {
            scopes.clear();
            break;
        };
        while !matches!(
            node.kind(),
            "function_declaration"
                | "property_declaration"
                | "class_declaration"
                | "init_declaration"
        ) {
            let Some(parent) = node.parent() else { break };
            node = parent;
        }
        if node.parent().is_none() || node.end_byte() > source.len() {
            scopes.clear();
            break;
        }
        let location = span(node);
        if !scopes.contains(&location) {
            scopes.push(location)
        }
    }
    for span in scopes {
        emit(Fact::Binding(Binding {
            name: "<damaged-body>".into(),
            scope: 0,
            target: None,
            module: None,
            imported_name: None,
            type_name: None,
            kind: "damaged_body",
            span,
        }))?;
    }
    let eof = SourceSpan::at(source, source.len(), source.len());
    walk::Input {
        source: &bytes,
        ..input
    }
    .extract(&candidate, session.fact_limit, cancel, &mut |mut item| {
        if let Some(mut span) = append::span(&item)
            && span.end_byte > source.len()
        {
            if span.start_byte >= source.len() {
                return Ok(());
            }
            span.end_byte = eof.end_byte;
            span.end_line = eof.end_line;
            span.end_column = eof.end_column;
            append::set_span(&mut item, span);
        }
        emit(item)
    })?;
    Ok(true)
}

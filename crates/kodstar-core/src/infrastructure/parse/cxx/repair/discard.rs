// Purpose: 불필요한 값을 버리는 C/C++ 문장의 잘못된 끝 토큰만 원위치에서 복구한다.
// Pattern: Syntax Recovery.
// Usage: 다른 보정 뒤에도 오류가 남은 트리의 후보와 재파싱한 문장을 대조한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/repair/mod.rs, crates/kodstar-core/src/infrastructure/parse/recovery.rs.

use crate::infrastructure::parse::recovery;
use tree_sitter::Tree;

pub(super) struct Discard {
    start: usize,
    pub end: usize,
    pub line: usize,
}

impl Discard {
    // An extra ')' can join the next parenthesized statement to this cast
    // as a spurious call. Never discard an operand, an invocation or a group.
    pub(super) fn damaged(tree: &Tree, source: &[u8]) -> Option<Self> {
        let issue = recovery::first_error(tree)?;
        let end = issue.end_byte.checked_sub(1)?;
        if source.get(end) != Some(&b')') || issue.start_byte > end {
            return None;
        }
        let mut error = tree.root_node().descendant_for_byte_range(end, end + 1)?;
        if !error.is_error() {
            error = error.parent()?;
        }
        if !error.is_error() || error.end_byte() != issue.end_byte {
            return None;
        }
        // Depending on the next token, Tree-sitter either wraps the entire
        // cast in ERROR or treats just the terminator as an erroneous child.
        let cast = if error.start_byte() == end {
            error.prev_named_sibling()?
        } else {
            let node = error.named_child(0)?;
            if error.named_child_count() != 1 || node.start_byte() != error.start_byte() {
                return None;
            }
            node
        };
        if cast.kind() != "cast_expression"
            || cast.has_error()
            || cast.child_by_field_name("value")?.kind() != "identifier"
            || &source[cast.child_by_field_name("type")?.byte_range()] != b"void"
            || cast.start_position().row != error.start_position().row
        {
            return None;
        }
        let start = cast.start_byte();
        let left = start.checked_sub(cast.start_position().column)?;
        let tail = &source[end + 1..];
        let right = memchr::memchr(b'\n', tail).unwrap_or(tail.len());
        let after = tail[..right].trim_ascii();
        if !source[left..start].trim_ascii().is_empty()
            || !source.get(cast.end_byte()..end)?.trim_ascii().is_empty()
            || (!after.is_empty() && !after.starts_with(b"//"))
        {
            return None;
        }
        Some(Self {
            start,
            end,
            line: issue.line,
        })
    }

    pub(super) fn restored(&self, tree: &Tree) -> bool {
        if tree.root_node().has_error() {
            return false;
        }
        tree.root_node()
            .named_descendant_for_byte_range(self.start, self.end + 1)
            .is_some_and(|node| {
                node.kind() == "expression_statement"
                    && node.byte_range() == (self.start..self.end + 1)
                    && node.named_child_count() == 1
                    && node
                        .named_child(0)
                        .is_some_and(|n| n.kind() == "cast_expression")
            })
    }
}

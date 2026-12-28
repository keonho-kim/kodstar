// Purpose: 원본 C/C++ 입력이 내부 매크로 표식을 구문으로 주입하지 못하게 검사.
// Pattern: Input Boundary.
// Usage: native parser가 보정 후 원래 바이트와 AST의 표식 위치를 대조.
// Related: crates/kodstar-core/src/infrastructure/parse/mod.rs, crates/kodstar-core/src/infrastructure/parse/cxx/repair/markers.rs.

use super::markers::MODIFIER;
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, Result};
use std::path::Path;
use tree_sitter::Tree;

pub(super) fn validate_original(
    tree: &Tree,
    path: &Path,
    source: &[u8],
    cancel: &Cancellation,
) -> Result<()> {
    cancel.check()?;
    let mut markers = memchr::memchr2_iter(b'@', MODIFIER, source);
    let Some(mut next) = markers.next() else {
        return Ok(());
    };
    let mut cursor = tree.root_node().walk();
    let mut steps = 0usize;
    loop {
        if steps.is_multiple_of(128) {
            cancel.check()?;
        }
        steps += 1;
        let node = cursor.node();
        // Preorder visits starts monotonically. Include the end position for
        // zero-width missing nodes attached to the previous parent.
        while next < node.start_byte() {
            let Some(at) = markers.next() else {
                return Ok(());
            };
            next = at;
        }
        if next == node.start_byte() && matches!(node.kind(), "identifier" | "type_qualifier") {
            return Err(Error::input(
                "source_syntax_error",
                format!(
                    "invalid native syntax marker in {} at {}:{}",
                    path.display(),
                    node.start_position().row + 1,
                    node.start_position().column + 1
                ),
                Some(node.start_position().row + 1),
            ));
        }
        if next <= node.end_byte() && cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return Ok(());
            }
        }
    }
}

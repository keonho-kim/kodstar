// Purpose: native 구문 근거의 겹친 구간을 병합하고 포함 관계를 판정.
// Pattern: Simple Module.
// Usage: evidence가 구간을 정규화하고 marker 선택기가 조회.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/repair/markers.rs, crates/kodstar-core/src/infrastructure/parse/cxx/repair/evidence.rs.

use std::ops::Range;

pub(super) fn coalesce(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_unstable_by_key(|range| range.start);
    ranges.dedup_by(|range, previous| {
        if previous.end < range.start {
            return false;
        }
        previous.end = previous.end.max(range.end);
        true
    });
    ranges
}

/// 구간은 시작 위치 순서로 정렬되어 있고 서로 겹치지 않아야 한다.
pub(super) fn contains(ranges: &[Range<usize>], offset: usize) -> bool {
    let index = ranges.partition_point(|range| range.start <= offset);
    index > 0 && ranges[index - 1].contains(&offset)
}

// An unrelated error may request fallback recovery. Never turn a macro
// already recognized by the grammar into a different declaration marker.
// Leave block bodies open to their own independent repairs.
pub(super) fn parsed_macro(
    node: tree_sitter::Node<'_>,
    kind: &str,
    source: &[u8],
) -> Option<Range<usize>> {
    match kind {
        "macro_group" => Some(node.child_by_field_name("name")?.byte_range()),
        "macro_block" | "macro_control" => {
            Some(node.start_byte()..node.child_by_field_name("body")?.start_byte())
        }
        "macro_signature"
        | "macro_init_attribute"
        | "macro_initializer_value"
        | "macro_callee"
        | "macro_statement"
        | "macro_declaration"
        | "macro_type"
        | "macro_suffix"
        | "macro_enumerator"
        | "macro_attribute"
        | "macro_decorator"
        | "macro_enum_gap"
        | "macro_field_type"
            if !node.has_error() =>
        {
            Some(node.byte_range())
        }
        "type_qualifier" if super::super::tokens::macro_name(&source[node.byte_range()]) => {
            Some(node.byte_range())
        }
        _ => None,
    }
}

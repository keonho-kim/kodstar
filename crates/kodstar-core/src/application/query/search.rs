// Purpose: 언어별 이름 키와 Unicode 경계로 정확·prefix 검색.
// Pattern: Simple Module.
// Usage: query 조정자가 Search 요청과 출력 한도를 전달.
// Related: crates/kodstar-core/src/application/query/mod.rs, crates/kodstar-core/src/application/query/selection.rs.

pub(super) mod ranked;
use super::selection::stream_symbols;
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::Result;
use crate::domain::resolve::lisp;
use crate::domain::results::{QuerySink, QuerySummary};
use rusqlite::Connection;

#[cfg(test)]
mod tests;

pub(super) fn run(
    c: &Connection,
    name: &str,
    prefix: bool,
    limit: Option<usize>,
    cancel: &Cancellation,
    sink: &mut dyn QuerySink,
    summary: &mut QuerySummary,
) -> Result<()> {
    let lisp = lisp::key(name);
    let rust = crate::domain::languages::Language::Rust.lookup_key(name);
    if prefix {
        let keys = [name, lisp.as_str(), rust.as_ref()];
        let ends = keys.map(upper_bound);
        // IN already deduplicates overlapping atom ranges. Keep the language
        // checks below even when multiple languages share a lookup key.
        let ranges = (0..keys.len())
            .filter(|&i| !keys[..i].contains(&keys[i]))
            .map(|i| {
                let (start, end) = (i + 1, i + 4);
                if ends[i].is_some() {
                    format!("SELECT id FROM atoms WHERE value>=?{start} AND value<?{end}")
                } else {
                    format!("SELECT id FROM atoms WHERE value>=?{start}")
                }
            })
            .collect::<Vec<_>>()
            .join(" UNION ALL ");
        let mut predicate = format!("s.name_key_id IN ({ranges}) AND (
            (s.language NOT IN ('commonlisp','rust') AND s.name_key>=?1 AND (?4 IS NULL OR s.name_key<?4))
            OR (s.language='commonlisp' AND s.name_key>=?2 AND (?5 IS NULL OR s.name_key<?5))
            OR (s.language='rust' AND s.name_key>=?3 AND (?6 IS NULL OR s.name_key<?6)))");
        if name.contains("::") {
            predicate.push_str(
                " OR s.qualified_name_id IN (SELECT id FROM atoms
                WHERE value>=?1 AND (?4 IS NULL OR value<?4))",
            );
        }
        stream_symbols(
            c,
            &predicate,
            &[&name, &lisp, &rust, &ends[0], &ends[1], &ends[2]],
            limit,
            cancel,
            sink,
            summary,
        )
    } else {
        let exact = "s.name_key_id IN (SELECT id FROM atoms WHERE value IN (?1,?2,?3)) AND (
                (s.language NOT IN ('commonlisp','rust') AND s.name_key=?1)
                OR (s.language='commonlisp' AND s.name_key=?2)
                OR (s.language='rust' AND s.name_key=?3))";
        let qualified;
        let predicate = if name.contains("::") {
            qualified =
                format!("{exact} OR s.qualified_name_id=(SELECT id FROM atoms WHERE value=?1)");
            &qualified
        } else {
            exact
        };
        stream_symbols(
            c,
            predicate,
            &[&name, &lisp, &rust],
            limit,
            cancel,
            sink,
            summary,
        )
    }
}

pub(super) fn upper_bound(prefix: &str) -> Option<String> {
    let mut chars: Vec<_> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        let mut scalar = u32::from(last) + 1;
        while scalar <= 0x10ffff {
            if let Some(next) = char::from_u32(scalar) {
                chars.push(next);
                return Some(chars.into_iter().collect());
            }
            scalar += 1;
        }
    }
    None
}

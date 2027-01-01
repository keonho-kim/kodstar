// Purpose: Python 상속 선형화 결과가 탐색 순서에 의존할 수 있는 경우를 판별한다.
// Pattern: Eligibility Guard.
// Usage: 병렬 해석 구간을 나누기 전 기반 관계가 확정된 쓰기 연결에서 호출한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/facts/parallel.rs, crates/kodstar-core/src/application/analysis/resolve/python/mro.rs.

use crate::domain::diagnostics::Result;
use rusqlite::Connection;

// Python may reuse a previously linearized class before checking the C3
// recursion limit. Keep the original order if any chain can reach that limit.
// UNION bounds exploration to one (target, depth) per level, even for cycles.
pub(super) fn deep_mro(c: &Connection) -> Result<bool> {
    if !c.query_row(
        "SELECT EXISTS(SELECT 1 FROM atoms WHERE value='python')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(false);
    }
    Ok(c.query_row(
        "WITH RECURSIVE bases(child,parent) AS MATERIALIZED (
           SELECT f.source_id,r.target_id FROM facts_rows f CROSS JOIN relationship_rows r ON r.fact_id=f.id
           WHERE f.relation=(SELECT id FROM atoms WHERE value='inherits')
           AND f.language=(SELECT id FROM atoms WHERE value='python')
           AND r.target_id IS NOT NULL AND r.resolution='resolved'),
         paths(id,level) AS (
           SELECT parent,1 FROM bases UNION
           SELECT b.parent,p.level+1 FROM paths p JOIN bases b ON b.child=p.id WHERE p.level<32)
         SELECT EXISTS(SELECT 1 FROM paths WHERE level=32)",[],|r|r.get(0),
    )?)
}

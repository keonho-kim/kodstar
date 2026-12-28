// Purpose: 기반 관계의 저장 위치와 무관하게 가장 가까운 멤버 선언을 찾는다.
// Pattern: Recursive Query.
// Usage: member_targets가 기반 관계의 확정 여부에 따라 쿼리를 선택한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/members.rs, crates/kodstar-core/src/application/analysis/resolve/facts.rs.

use std::sync::LazyLock;

pub(super) fn query(prepared: bool) -> &'static str {
    static LIVE: LazyLock<String> = LazyLock::new(|| {
        traversal("SELECT r.target_id FROM owners o
            CROSS JOIN relationship_rows r ON r.source_id=o.id
            CROSS JOIN facts_rows f ON f.id=r.fact_id
            WHERE r.resolution='resolved' AND r.target_id IS NOT NULL
              AND f.relation IN (SELECT id FROM atoms WHERE value IN ('inherits','implements','mixes_in'))")
    });
    static PREPARED: LazyLock<String> = LazyLock::new(|| {
        traversal(
            "SELECT b.target_id FROM owners o
            CROSS JOIN resolution_member_bases b ON b.source_id=o.id WHERE 1",
        )
    });
    if prepared { &PREPARED } else { &LIVE }
}

fn traversal(parents: &str) -> String {
    // Each owner follows the same precedence regardless of the root that
    // reached it. UNION visits shared ancestors once and breaks cycles.
    let matching = "m.owner_id IN (
        SELECT symbol_id FROM symbol_aliases WHERE canonical_id=o.id
        UNION ALL SELECT o.id WHERE NOT EXISTS(
          SELECT 1 FROM symbol_aliases WHERE symbol_id=o.id))
        AND CASE WHEN ?2 THEN m.name_key ELSE m.name END=(SELECT id FROM atoms WHERE value=?1)";
    format!(
        "WITH RECURSIVE owners(id) AS (
            SELECT COALESCE(a.canonical_id,s.id)
            FROM resolution_candidates c CROSS JOIN symbols_rows s ON s.id=c.id
            LEFT JOIN symbol_aliases a ON a.symbol_id=s.id
            UNION {parents}
              AND NOT EXISTS(SELECT 1 FROM symbols_rows m WHERE {matching})
         ) INSERT OR IGNORE INTO resolution_members
           SELECT m.id FROM owners o CROSS JOIN symbols_rows m WHERE {matching}"
    )
}

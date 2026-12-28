// Purpose: 의미 사실이 작은 대용량 include 입력의 독립 예산 회귀.
// Pattern: Integration Test.
// Usage: engine 통합 검사가 fact batch와 무관하게 header 입력을 처리하는지 확인.
// Related: crates/kodstar-core/tests/support/mod.rs, crates/kodstar-core/tests/engine.rs.

use crate::support::*;
use kodstar_core::*;

#[test]
fn include_bytes_are_separate_from_fact_transport_and_preserve_local_calls() -> TestResult {
    let p = Project::new()?;
    for i in 0..3 {
        p.write(
            &format!("part{i}.hpp"),
            &format!("/*{}*/\nint part{i}(){{return {i};}}", "x".repeat(1450000)),
        )?;
    }
    p.write("main.cpp","#include \"part0.hpp\"\n#include \"part1.hpp\"\n#include \"part2.hpp\"\nint leaf(int n){return n;}int caller(){return leaf(1);}")?;
    assert_eq!(p.build(false)?.coverage.analyzed_files, 4);
    let rows = p.query(Query::Explain {
        selector: selector("main.cpp", "caller"),
    })?;
    assert!(
        relationships(&rows)
            .iter()
            .any(|r| r.resolution == "resolved"
                && r.target.as_ref().is_some_and(|t| t.name == "leaf"))
    );
    Ok(())
}

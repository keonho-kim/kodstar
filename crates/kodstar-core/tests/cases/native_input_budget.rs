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

#[test]
fn large_c_keeps_declarations_guards_and_calls_across_windows() -> TestResult {
    let p = Project::new()?;
    let mut src = String::from(
        "int leaf(int n){return n;}\n#define callback_hook(x)\nvoid apply(int (*cb)(int));\n#if FEATURE\n",
    );
    let filler = format!("/*{}*/\n#if CONFIG\n/* no-op */\n#endif\n", "x".repeat(510));
    src.push_str(&filler.repeat(2100));
    src.push_str("int here(void){return leaf(\n#if CONFIG\n3\n#else\n2\n#endif\n); }\n#endif\n");
    src.push_str("int flags=1\n#if CFG\n#define BIT 4\n#endif\n#if MORE\n | BIT\n#endif\n;\n");
    let line = src.lines().count() + 1;
    src.push_str("int after(void){apply(callback_hook);return leaf(2);}\n");
    p.write("large.c", &src)?;
    let result = p.build(false)?;
    assert_eq!(result.coverage.partial_files, 0);
    let symbols = p.query(Query::Symbols {
        file: "large.c".into(),
    })?;
    assert!(
        symbols
            .rows
            .iter()
            .any(|r| matches!(r,QueryRow::Symbol(s) if s.name=="after" && s.definition.line==line))
    );
    assert!(symbols.rows.iter().any(|r|matches!(r,QueryRow::Symbol(s) if s.name=="here" && s.condition.as_deref().is_some_and(|c|c.contains("FEATURE")))));
    assert!(symbols.rows.iter().any(|r|matches!(r,QueryRow::Symbol(s) if s.name=="BIT" && s.condition.as_deref().is_some_and(|g|g.contains("CFG")))));
    let rows = p.query(Query::Explain {
        selector: selector("large.c", "after"),
    })?;
    assert!(
        relationships(&rows).iter().any(
            |r| r.site.span.line == line && r.target.as_ref().is_some_and(|s| s.name == "leaf")
        )
    );
    Ok(())
}

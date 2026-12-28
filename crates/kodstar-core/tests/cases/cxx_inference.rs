// Purpose: 헤더 내 기본형 인자와 단순 템플릿의 반환형을 사용한 오버로드 선택을 검증한다.
// Pattern: Integration Test.
// Usage: engine이 C++ 헤더의 호출 대상을 조회하고 증분·전체 결과를 비교한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/arguments.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/overloads.rs.

use crate::support::{snapshot::normalized_index, *};
use kodstar_core::*;

fn check_target(p: &Project, function: &str, parameter: &str) -> TestResult {
    let rows = p.query(Query::Explain {
        selector: selector("api.hpp", function),
    })?;
    let calls: Vec<_> = relationships(&rows)
        .into_iter()
        .filter(|e| e.relation == "calls" && e.target.as_ref().is_some_and(|t| t.name == "pick"))
        .collect();
    assert_eq!(calls.len(), 1, "{function}: {:?}", rows.rows);
    let call = calls[0];
    assert_eq!(call.resolution, "resolved", "{function}: {call:?}");
    assert!(
        call.target
            .as_ref()
            .is_some_and(|t| t.signature.contains(parameter)),
        "{function}: {call:?}"
    );
    Ok(())
}

#[test]
fn cpp_primitive_aliases_and_shadowed_locals_follow_the_visible_declaration() -> TestResult {
    let p = Project::new()?;
    let source = r#"using Count = int;
typedef double Real;
int pick(Count x) { return x; }
double pick(double x) { return x; }
int parameter(Count x) { return pick(x); }
double inner() { int x=1; { Real x=2.0; return pick(x); } }
double update() { Real x=2; return pick(x); }
"#;
    p.write("api.hpp", source)?;
    p.build(false)?;
    check_target(&p, "parameter", "Count")?;
    check_target(&p, "inner", "double")?;
    check_target(&p, "update", "double")?;
    p.write("api.hpp", &source.replace("Real x=2;", "int x=2;"))?;
    let incremental = p.build(false)?;
    check_target(&p, "update", "Count")?;
    let prior = normalized_index(&incremental)?;
    assert_eq!(prior, normalized_index(&p.build(true)?)?);
    Ok(())
}

#[test]
fn cpp_template_results_substitute_the_returned_parameter() -> TestResult {
    let p = Project::new()?;
    p.write(
        "api.hpp",
        r#"int pick(int x) { return x; }
double pick(double x) { return x; }
template<class T> T identity(T x) { return x; }
template<typename A, typename B> B second(A a, B b) { return b; }
int nested() { return pick(identity(1)); }
double other() { return pick(second(1,2.5)); }
double fixed() { return pick(identity<double>(1)); }
double through_auto() { auto n=identity(2.5); return pick(n); }
"#,
    )?;
    p.build(false)?;
    check_target(&p, "nested", "int")?;
    for caller in ["other", "fixed", "through_auto"] {
        check_target(&p, caller, "double")?;
    }
    Ok(())
}

#[test]
fn cpp_uncertain_producers_do_not_discard_overloads() -> TestResult {
    let p = Project::new()?;
    p.write(
        "api.hpp",
        r#"int pick(int x) { return x; }
double pick(double x) { return x; }
template<class T> T convert(T x) { return x; }
double convert(int x) { return x; }
int overloaded() { return pick(convert(1)); }
int unknown(long x) { return pick(x); }
template<class T> int dependent(T x) { return pick(x); }
"#,
    )?;
    p.build(false)?;
    for caller in ["overloaded", "unknown", "dependent"] {
        let rows = p.query(Query::Explain {
            selector: selector("api.hpp", caller),
        })?;
        let count = relationships(&rows)
            .iter()
            .filter(|e| {
                e.relation == "calls"
                    && e.target.as_ref().is_some_and(|t| t.name == "pick")
                    && e.resolution == "ambiguous"
            })
            .count();
        assert_eq!(count, 2, "{caller}: {:?}", rows.rows);
    }
    Ok(())
}

// Purpose: 소스 기반 오버로드·템플릿·매크로 호출 해석 회귀.
// Pattern: Integration Test.
// Usage: engine 통합 테스트에서 함수 관계를 확인.
// Related: crates/kodstar-core/tests/support/mod.rs, crates/kodstar-core/tests/engine.rs.

use crate::support::*;
use kodstar_core::*;

#[test]
fn source_selects_the_actual_overload_and_template_specialization() -> TestResult {
    let p = Project::new()?;
    p.write("main.cpp", "int pick(int n) { return n; }\ndouble pick(double n) { return n; }\ntemplate<typename T> T identity(T n) { return n; }\nint caller() { return pick(identity(1)) + int(pick(2.0)); }\n")?;
    p.build(false)?;
    let rows = p.query(Query::Deps {
        selector: selector("main.cpp", "caller"),
    })?;
    let calls: Vec<_> = relationships(&rows)
        .into_iter()
        .filter(|r| r.relation == "calls")
        .collect();
    assert_eq!(
        calls
            .iter()
            .filter(|r| r.target.as_ref().is_some_and(|t| t.name == "pick"))
            .count(),
        2,
        "{calls:?}"
    );
    assert!(calls.iter().all(|r| r.resolution == "resolved"));
    Ok(())
}

#[test]
fn source_indexes_macro_generated_functions_and_their_calls() -> TestResult {
    let p = Project::new()?;
    p.write("main.c", "#define DEFINE(name) int name(int value) { return value; }\nDEFINE(expanded)\nint caller(void) { return expanded(1); }\n")?;
    p.build(false)?;
    let rows = p.query(Query::Deps {
        selector: selector("main.c", "caller"),
    })?;
    assert!(
        relationships(&rows)
            .iter()
            .any(|r| r.resolution == "resolved"
                && r.target.as_ref().is_some_and(|t| t.name == "expanded"))
    );
    Ok(())
}

#[test]
fn header_changes_retarget_consumers_and_match_full_analysis() -> TestResult {
    let p = Project::new()?;
    let header = "inline int pick(int n) { return n; }\ninline double pick(double n) { return n; }\nusing Value = int;\n";
    p.write("api.hpp", header)?;
    p.write(
        "main.cpp",
        "#include \"api.hpp\"\nint caller() { Value n = 1; return int(pick(n)); }\n",
    )?;
    p.write("other.cpp", "int unrelated() { return 1; }\n")?;
    p.build(false)?;
    p.write("api.hpp", &header.replace("Value = int", "Value = double"))?;
    let update = p.build(false)?;
    assert_eq!(update.parsed_files, 1);
    let rows = p.query(Query::Deps {
        selector: selector("main.cpp", "caller"),
    })?;
    assert!(relationships(&rows).iter().any(|r| {
        r.resolution == "resolved"
            && r.target
                .as_ref()
                .is_some_and(|t| t.name == "pick" && t.signature.contains("double"))
    }));
    let incremental = snapshot::normalized_index(&update)?;
    let full = p.build(true)?;
    assert_eq!(incremental, snapshot::normalized_index(&full)?);
    Ok(())
}

#[test]
fn argument_only_edits_change_overload_targets_without_rewriting_other_calls() -> TestResult {
    let p = Project::new()?;
    let code = "int pick(int n){return n;} double pick(double n){return n;}\nint caller(){return int(pick(1));}\nint stable(){return pick(7);}\n";
    p.write("main.cpp", code)?;
    p.build(false)?;
    p.write("main.cpp", &code.replace("pick(1)", "pick(2.0)"))?;
    let update = p.build(false)?;
    let rows = p.query(Query::Deps {
        selector: selector("main.cpp", "caller"),
    })?;
    assert!(relationships(&rows).iter().any(|r| {
        r.resolution == "resolved"
            && r.target
                .as_ref()
                .is_some_and(|t| t.signature.contains("double"))
    }));
    assert_eq!(
        snapshot::normalized_index(&update)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn object_macro_function_names_keep_the_definition_location() -> TestResult {
    let p = Project::new()?;
    p.write(
        "main.c",
        "#define NAME actual\nint NAME(void) { return 1; }\nint caller(void) { return NAME(); }\n",
    )?;
    p.build(false)?;
    let rows = p.query(Query::Deps {
        selector: selector("main.c", "caller"),
    })?;
    assert!(relationships(&rows).iter().any(
        |r| r.resolution == "resolved" && r.target.as_ref().is_some_and(|t| t.name == "actual")
    ));
    Ok(())
}

#[test]
fn a_conditional_first_token_does_not_condition_later_file_definitions() -> TestResult {
    let p = Project::new()?;
    p.write(
        "api.hpp",
        "inline int pick(int n){return n;}\nusing Value = int;",
    )?;
    p.write("main.cpp", "#if __has_include(\"outside.h\")\n#error inaccessible_header\n#endif\n#include <stddef.h>\n#include \"api.hpp\"\n#define DEFINE(name) int name(int value){return pick(value);}\nDEFINE(expanded)\nint caller(){Value value=1;return pick(value)+expanded(2);}")?;
    p.build(false)?;
    let rows = p.query(Query::Symbols {
        file: "main.cpp".into(),
    })?;
    let callers: Vec<_> = rows
        .rows
        .iter()
        .filter_map(|r| match r {
            QueryRow::Symbol(s) if s.name == "caller" => Some(s),
            _ => None,
        })
        .collect();
    assert_eq!(callers.len(), 1, "{callers:?}");
    assert!(callers[0].condition.is_none(), "{callers:?}");
    let rows = p.query(Query::Deps {
        selector: selector("main.cpp", "caller"),
    })?;
    assert!(
        relationships(&rows)
            .iter()
            .any(|r| r.resolution == "resolved"
                && r.target.as_ref().is_some_and(|t| t.name == "expanded"))
    );
    Ok(())
}

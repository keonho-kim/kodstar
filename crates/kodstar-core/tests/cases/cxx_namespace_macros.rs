// Purpose: 매크로로 감싼 C++ 함수의 후보와 포함·정의 범위를 검증한다.
// Pattern: Integration Test.
// Usage: engine 테스트가 실제 호출 지점의 가시성과 정의 변경을 확인한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/namespace_macros.rs, crates/kodstar-core/tests/support/mod.rs.

use crate::support::*;
use kodstar_core::*;

fn check(p: &Project, caller: &str, expected: Option<&str>) -> TestResult {
    let result = p.query(Query::Explain {
        selector: selector("client.hpp", caller),
    })?;
    let edges = relationships(&result);
    let calls: Vec<_> = edges.iter().filter(|e| e.relation == "calls").collect();
    assert!(!calls.is_empty(), "{caller}: {edges:?}");
    if let Some(expected) = expected {
        assert!(
            calls.iter().any(|e| e.resolution == "candidate"
                && e.target.as_ref().is_some_and(|s| s.file == "api.hpp"
                    && s.qualified_name == expected
                    && s.definitions.is_empty())),
            "{caller}: {calls:?}"
        );
    } else {
        assert!(
            calls.iter().all(|e| e.target.is_none()),
            "{caller}: {calls:?}"
        );
    }
    Ok(())
}

#[test]
fn included_alias_and_nested_namespace_keep_the_original_symbol_identity() -> TestResult {
    let p = Project::new()?;
    p.write(
        "prefix.hpp",
        "#ifndef LIB\n#define LIB demo\n#endif\n#define PUSH namespace LIB {\n#define POP }\n",
    )?;
    p.write("bridge.hpp", "#include \"prefix.hpp\"\n")?;
    p.write("api.hpp", "#include \"bridge.hpp\"\nPUSH\nint read();\nnamespace cfg { int load(); }\nPOP\nint outside();\n")?;
    p.write(
        "client.hpp",
        r#"int before(){return demo::read();}
#include "api.hpp"
int direct(){return demo::read();}
int nested(){return demo::cfg::load();}
int after(){return demo::outside();}
"#,
    )?;
    p.build(false)?;
    check(&p, "before", None)?;
    check(&p, "direct", Some("read"))?;
    check(&p, "nested", Some("cfg::load"))?;
    check(&p, "after", None)?;
    p.write("bridge.hpp", "#include \"prefix.hpp\"\n#undef LIB\n")?;
    let changed = p.build(false)?;
    check(&p, "direct", None)?;
    check(&p, "nested", None)?;
    assert_eq!(
        snapshot::normalized_index(&changed)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn literal_namespace_requires_a_visible_balanced_pair() -> TestResult {
    let p = Project::new()?;
    p.write(
        "client.hpp",
        "#include \"api.hpp\"\nint caller(){return demo::run();}\n",
    )?;
    for (opening, closing, visible) in [
        ("namespace demo {", "}", true),
        ("namespace demo {", "}}", false),
        ("namespace demo {", "}\n#undef FINISH", false),
        ("namespace demo {", "}\n#undef START", false),
        (
            "namespace demo {",
            "}\n#define START namespace other {",
            false,
        ),
        ("namespace de ## mo {", "}", true),
        ("namespace de ## + {", "}", false),
        ("namespace demo { inline namespace v2 {", "}}", true),
        ("namespace demo { namespace v2 {", "}}", false),
        ("namespace demo { int extra;", "}", false),
        ("namespace other {", "}", false),
    ] {
        p.write(
            "api.hpp",
            &format!(
                "#define START {opening}\n#define FINISH {closing}\nSTART\nint run();\nFINISH\n"
            ),
        )?;
        p.build(false)?;
        check(&p, "caller", visible.then_some("run"))?;
    }
    Ok(())
}

#[test]
fn pasted_namespace_boundaries_retain_the_nested_definition_reference() -> TestResult {
    let p = Project::new()?;
    p.write(
        "parts.hpp",
        "#define JOIN(a,b) a ## b\n#define PUSH namespace JOIN(de,mo) {\n#define POP }\n",
    )?;
    p.write("api.hpp", "#include \"parts.hpp\"\nPUSH\nint run();\nPOP\n")?;
    p.write(
        "client.hpp",
        "#include \"api.hpp\"\nint caller(){return demo::run();}\n",
    )?;
    p.build(false)?;
    check(&p, "caller", Some("run"))?;
    let result = p.run(Command::Query(Box::new(QueryRequest {
        query: Query::Refs {
            selector: selector("parts.hpp", "JOIN"),
        },
        options: QueryOptions {
            evidence: kodstar_core::Evidence::All,
            refresh: Refresh::None,
            ..Default::default()
        },
    })))?;
    assert!(
        relationships(&result)
            .iter()
            .any(|e| e.rule == "native_macro_expansion"
                && e.source.file == "api.hpp"
                && e.resolution == "candidate"),
        "{:?}",
        result.rows
    );
    Ok(())
}

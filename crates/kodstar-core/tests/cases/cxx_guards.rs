// Purpose: C/C++ whole-file guard 정규화와 일반 feature 조건 보존 회귀.
// Pattern: Integration Test.
// Usage: engine 통합 테스트에서 실행.
// Related: crates/kodstar-core/tests/engine.rs, crates/kodstar-core/tests/support/mod.rs.

use crate::support::*;
use kodstar_core::*;

const SPLIT: &str = "int alternate(\n#if FEATURE\nint value\n#else\ndouble value\n#endif\n);\n";

#[test]
fn projected_headers_only_merge_declarations_inside_a_whole_file_guard() -> TestResult {
    let p = Project::new()?;
    p.write(
        "impl.hpp",
        "#include \"api.hpp\"\nint target(int n){return n;}\n",
    )?;
    p.write(
        "user.hpp",
        "#include \"api.hpp\"\nint caller(){return target(1);}\n",
    )?;
    for (prefix, suffix, merged) in [
        (
            "// license\n#ifndef API_HPP\n#define API_HPP\n",
            "#endif // API_HPP\n",
            true,
        ),
        (
            "#if !defined(API_HPP)\n#define API_HPP\n",
            "#endif\n/* end */",
            true,
        ),
        ("#ifndef API_HPP\n#define OTHER\n", "#endif\n", false),
        (
            "#ifndef API_HPP\n#define API_HPP\n",
            "#else\nint fallback();\n#endif\n",
            false,
        ),
        (
            "#ifndef API_HPP\n#define API_HPP\n",
            "#endif\nint outside();\n",
            false,
        ),
        (
            "#if FLAG\n#endif\n#ifndef API_HPP\n#define API_HPP\n",
            "#endif\n",
            false,
        ),
    ] {
        p.write(
            "api.hpp",
            &format!("{prefix}int target(int n);\n{SPLIT}{suffix}"),
        )?;
        p.build(false)?;
        let result = p.query(Query::Explain {
            selector: selector("user.hpp", "caller"),
        })?;
        let edge = relationships(&result)
            .into_iter()
            .find(|r| r.relation == "calls")
            .ok_or("missing call")?;
        assert_eq!(
            edge.resolution,
            if merged { "resolved" } else { "candidate" },
            "{prefix}: {edge:?}"
        );
        let target = edge.target.as_ref().ok_or("missing declaration")?;
        assert_eq!(
            target.definitions.len(),
            if merged { 2 } else { 0 },
            "{prefix} ... {suffix}: {target:?}"
        );
    }
    Ok(())
}

#[test]
fn projected_conditional_pragma_does_not_suppress_a_second_include() -> TestResult {
    let p = Project::new()?;
    p.write("user.hpp", "#include \"api.hpp\"\n#undef SCALE\n#include \"api.hpp\"\nint caller(){return SCALE(3);}\n")?;
    for (directive, visible) in [
        ("#if ENABLED\n#pragma once\n#endif\n", true),
        ("#pragma once\n", false),
    ] {
        p.write(
            "api.hpp",
            &format!("{directive}#define SCALE(x) ((x)*2)\n{SPLIT}"),
        )?;
        p.build(false)?;
        let result = p.query(Query::Explain {
            selector: selector("user.hpp", "caller"),
        })?;
        assert_eq!(
            relationships(&result).iter().any(|r| r
                .target
                .as_ref()
                .is_some_and(|s| { s.name == "SCALE" && s.kind == "macro" })),
            visible,
            "{directive}: {:?}",
            result.rows
        );
    }
    Ok(())
}

#[test]
fn cpp_whole_header_guards_do_not_split_matching_members_and_free_functions() -> TestResult {
    for directive in ["#ifndef API_HPP", "#if !defined(API_HPP)"] {
        let p = Project::new()?;
        p.write("api.hpp",&format!("{directive}\n#define API_HPP\nstruct Worker {{void run();}};\nint target(int input);\n#endif\n"))?;
        p.write(
            "impl.cpp",
            "#include \"api.hpp\"\nvoid Worker::run(){}\nint target(int value){return value;}\n",
        )?;
        p.write(
            "main.cpp",
            "#include \"api.hpp\"\nvoid caller(Worker &value){value.run();target(1);}\n",
        )?;
        p.build(false)?;
        let rows = p.query(Query::Deps {
            selector: selector("main.cpp", "caller"),
        })?;
        for name in ["run", "target"] {
            assert!(
                relationships(&rows).iter().any(|e| e.relation == "calls"
                    && e.resolution == "resolved"
                    && e.target
                        .as_ref()
                        .is_some_and(|t| t.name == name && t.definitions.len() == 2)),
                "{:?}",
                rows.rows
            );
        }
    }
    Ok(())
}

#[test]
fn cpp_feature_conditions_inside_header_guards_remain_part_of_the_identity() -> TestResult {
    let p = Project::new()?;
    p.write("api.hpp","#ifndef API_HPP\n#define API_HPP\nstruct Worker {\n#ifdef FEATURE\nvoid run();\n#endif\n};\n#endif\n")?;
    p.write(
        "impl.cpp",
        "#include \"api.hpp\"\n#ifdef FEATURE\nvoid Worker::run(){}\n#endif\n",
    )?;
    p.write(
        "main.cpp",
        "#include \"api.hpp\"\nvoid caller(Worker &value){value.run();}\n",
    )?;
    p.build(false)?;
    let rows = p.query(Query::Explain {
        selector: selector("main.cpp", "caller"),
    })?;
    assert!(
        relationships(&rows).iter().any(|e| e.relation == "calls"
            && e.resolution == "candidate"
            && e.target.as_ref().is_some_and(|t| t.name == "run"
                && t.definitions.len() == 2
                && t.condition.as_ref().is_some_and(|s| s.contains("FEATURE")))),
        "{:?}",
        rows.rows
    );
    Ok(())
}

#[test]
fn cpp_conditions_without_a_matching_guard_definition_keep_distinct_declarations() -> TestResult {
    for body in [
        "#ifndef FEATURE\nint target(int value);\n#endif\n",
        "#ifndef API_HPP\n#define OTHER\nint target(int value);\n#endif\n",
    ] {
        let p = Project::new()?;
        p.write("api.hpp", body)?;
        p.write(
            "impl.cpp",
            "#include \"api.hpp\"\nint target(int value){return value;}\n",
        )?;
        p.write(
            "main.cpp",
            "#include \"api.hpp\"\nint caller(){return target(1);}",
        )?;
        p.build(false)?;
        let rows = p.query(Query::Explain {
            selector: selector("main.cpp", "caller"),
        })?;
        assert!(
            relationships(&rows).iter().any(|e| e.relation == "calls"
                && e.resolution == "candidate"
                && e.target.as_ref().is_some_and(|t| t.name == "target"
                    && t.definitions.is_empty()
                    && t.condition.is_some())),
            "{:?}",
            rows.rows
        );
    }
    Ok(())
}

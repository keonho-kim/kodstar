// Purpose: 직접 include 증명, 검색 루트 충돌과 인라인 헤더의 가시 범위를 검증한다.
// Pattern: Integration Test.
// Usage: engine 테스트가 독립된 C/C++ 프로젝트를 인덱싱하고 호출 결과를 비교한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/headers.rs, crates/kodstar-core/tests/support/mod.rs.

use crate::support::*;
use kodstar_core::*;

#[test]
fn inferred_search_roots_never_merge_an_unrelated_definition() -> TestResult {
    let p = Project::new()?;
    for path in ["external_api/api.hpp", "include/api.hpp"] {
        p.write(path, "int target(int n);\n")?;
    }
    p.write("impl.cpp", "#if !__has_include(\"include/api.hpp\")\n#error absent\n#endif\n#include <api.hpp>\nint target(int n){return n;}\n")?;
    for folder in ["external_api", "include"] {
        p.write(
            &format!("{folder}/user.hpp"),
            "#include \"api.hpp\"\nint caller(){return target(1);}\n",
        )?;
    }
    p.build(false)?;
    for (folder, expected) in [("external_api", 0), ("include", 0)] {
        let result = p.query(Query::Deps {
            selector: selector(&format!("{folder}/user.hpp"), "caller"),
        })?;
        assert!(
            relationships(&result).iter().any(|r| r.relation == "calls"
                && r.target
                    .as_ref()
                    .is_some_and(|t| t.name == "target" && t.definitions.len() == expected)),
            "{folder}: {:?}",
            result.rows
        );
    }
    Ok(())
}

#[test]
fn repeated_include_sites_do_not_resolve_names_before_the_directive() -> TestResult {
    let p = Project::new()?;
    p.write(
        "api.hpp",
        "#pragma once\nint target();\nnamespace Lib { int operation(); }\n",
    )?;
    p.write(
        "unrelated.hpp",
        "int isolated(){return Lib::operation();}\n",
    )?;
    p.write(
        "consumer.hpp",
        r#"int before(){return target()+Lib::operation();}
#if FEATURE
#include "api.hpp"
#endif
int maybe(){return target();}
#include "api.hpp"
int after(){return target()+Lib::operation();}
"#,
    )?;
    p.build(false)?;
    let query = |name| {
        p.query(Query::Explain {
            selector: selector("consumer.hpp", name),
        })
    };
    let unrelated = p.query(Query::Explain {
        selector: selector("unrelated.hpp", "isolated"),
    })?;
    for early in [query("before")?, unrelated] {
        let edges = relationships(&early);
        assert!(
            edges
                .iter()
                .any(|r| r.relation == "calls" && r.expression == "Lib::operation"),
            "{:?}",
            early.rows
        );
        assert!(
            !edges
                .iter()
                .any(|r| r.relation == "calls" && r.target.is_some()),
            "{:?}",
            early.rows
        );
    }
    let conditional = query("maybe")?;
    assert!(
        relationships(&conditional)
            .iter()
            .any(|r| r.relation == "calls"
                && r.resolution == "candidate"
                && r.target.as_ref().is_some_and(|t| t.name == "target")),
        "{:?}",
        conditional.rows
    );
    let late = query("after")?;
    for name in ["target", "operation"] {
        assert!(
            relationships(&late).iter().any(|r| r.relation == "calls"
                && r.resolution == "resolved"
                && r.target.as_ref().is_some_and(|t| t.name == name)),
            "{:?}",
            late.rows
        );
    }
    Ok(())
}

#[test]
fn a_later_include_cannot_assign_an_out_of_line_method_owner() -> TestResult {
    let p = Project::new()?;
    p.write("worker.hpp", "struct Worker { void run(); };\n")?;
    p.write(
        "impl.hpp",
        "void Worker::run(){}\n#include \"worker.hpp\"\n",
    )?;
    p.build(false)?;
    let declarations = p.query(Query::Symbols {
        file: "worker.hpp".into(),
    })?;
    assert!(
        declarations
            .rows
            .iter()
            .any(|r| matches!(r, QueryRow::Symbol(s)
        if s.name == "run" && s.definitions.is_empty())),
        "{:?}",
        declarations.rows
    );
    Ok(())
}

#[test]
fn guarded_relative_include_connects_declarations_but_a_feature_branch_does_not() -> TestResult {
    let p = Project::new()?;
    p.write("api.hpp", "int target(int n);\n")?;
    p.write(
        "detail/bridge.hpp",
        "#ifndef BRIDGE_HPP\n#define BRIDGE_HPP\n#include \"../api.hpp\"\n#endif\n",
    )?;
    p.write(
        "impl.hpp",
        "#include \"detail/bridge.hpp\"\nint target(int n){return n;}\n",
    )?;
    p.write(
        "user.hpp",
        "#include \"api.hpp\"\nint caller(){return target(1);}\n",
    )?;
    let query = || {
        p.query(Query::Deps {
            selector: selector("user.hpp", "caller"),
        })
    };
    p.build(false)?;
    let merged = query()?;
    assert!(
        relationships(&merged).iter().any(|r| r.relation == "calls"
            && r.target
                .as_ref()
                .is_some_and(|t| t.name == "target" && t.definitions.len() == 2)),
        "{:?}",
        merged.rows
    );
    p.write(
        "detail/bridge.hpp",
        "#ifdef FEATURE\n#include \"../api.hpp\"\n#endif\n",
    )?;
    let changed = p.build(false)?;
    let separate = query()?;
    assert!(
        relationships(&separate)
            .iter()
            .any(|r| r.relation == "calls"
                && r.target
                    .as_ref()
                    .is_some_and(|t| t.name == "target" && t.definitions.is_empty())),
        "{:?}",
        separate.rows
    );
    assert_eq!(
        snapshot::normalized_index(&changed)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn nested_search_roots_yield_only_a_unique_candidate() -> TestResult {
    let p = Project::new()?;
    let file = "pkg/src/detail/view.hpp";
    p.write("pkg/include/sdk/api.hpp", "inline int target(){return 1;}")?;
    p.write(
        file,
        "#include <sdk/api.hpp>\nint run(){return target();}\n",
    )?;
    p.build(false)?;
    let query = || {
        p.query(Query::Explain {
            selector: selector(file, "run"),
        })
    };
    let unique = query()?;
    assert!(
        relationships(&unique).iter().any(|r| r.relation == "calls"
            && r.resolution == "candidate"
            && r.target
                .as_ref()
                .is_some_and(|t| t.file == "pkg/include/sdk/api.hpp")),
        "{:?}",
        unique.rows
    );
    p.write("pkg/lib/sdk/api.hpp", "inline int target(){return 2;}")?;
    p.build(false)?;
    let duplicate = query()?;
    assert!(
        !relationships(&duplicate)
            .iter()
            .any(|r| r.relation == "calls" && r.target.is_some()),
        "{:?}",
        duplicate.rows
    );
    Ok(())
}

#[test]
fn inline_header_cannot_see_later_declarations_or_choose_between_owners() -> TestResult {
    let p = Project::new()?;
    p.write(
        "api-inl.h",
        "static inline int caller(void){return target();}\n",
    )?;
    let query = || {
        p.query(Query::Explain {
            selector: selector("api-inl.h", "caller"),
        })
    };
    let declaration = "static inline int target(void){return 1;}\n";
    let include = "#include \"api-inl.h\"\n";
    p.write("api.h", &format!("{include}{declaration}"))?;
    p.build(false)?;
    let late = query()?;
    assert!(
        !relationships(&late)
            .iter()
            .any(|r| r.relation == "calls" && r.target.is_some())
    );
    p.write("api.h", &format!("{declaration}{include}"))?;
    p.write("other.h", include)?;
    p.build(false)?;
    let ambiguous = query()?;
    assert!(
        !relationships(&ambiguous)
            .iter()
            .any(|r| r.relation == "calls" && r.target.is_some())
    );
    std::fs::remove_file(p.root.join("other.h"))?;
    p.build(false)?;
    let unique = query()?;
    assert!(
        relationships(&unique).iter().any(|r| r.relation == "calls"
            && r.resolution == "resolved"
            && r.target
                .as_ref()
                .is_some_and(|t| t.name == "target" && t.file == "api.h")),
        "{:?}",
        unique.rows
    );
    Ok(())
}

#[test]
fn only_matching_includes_affect_the_certainty_of_a_call() -> TestResult {
    let p = Project::new()?;
    p.write("base.hpp", "inline int target(int n){return n;}")?;
    p.write("worker.cpp","#if FEATURE\n#include \"optional.hpp\"\n#endif\n#include \"base.hpp\"\nint caller(){return target(1);}")?;
    for (body, count) in [
        ("int other();", 1),
        ("double target(double);", 2),
        ("int other();", 1),
    ] {
        p.write("optional.hpp", body)?;
        let update = p.build(false)?;
        let query = p.query(Query::Explain {
            selector: selector("worker.cpp", "caller"),
        })?;
        let calls = relationships(&query)
            .into_iter()
            .filter(|e| e.relation == "calls")
            .collect::<Vec<_>>();
        assert_eq!(calls.len(), count, "{calls:?}");
        if count == 1 {
            assert_eq!(calls[0].resolution, "resolved", "{calls:?}");
        } else {
            assert!(calls.iter().all(|r| r.resolution == "ambiguous"));
        }
        assert_eq!(
            snapshot::normalized_index(&update)?,
            snapshot::normalized_index(&p.build(true)?)?
        );
    }
    Ok(())
}

#[test]
fn breaking_an_include_cycle_only_removes_the_lost_paths() -> TestResult {
    let p = Project::new()?;
    p.write("a.h", "#pragma once\n#include \"b.h\"\nint from_a(void);\n")?;
    p.write("b.h", "#pragma once\n#include \"a.h\"\nint from_b(void);\n")?;
    for name in ["a", "b"] {
        p.write(
            &format!("{name}.c"),
            &format!(
                "#include \"{name}.h\"\nint use_{name}(void) {{ return from_a()+from_b(); }}\n"
            ),
        )?;
    }
    let targets = |name: &str| -> kodstar_core::Result<Vec<String>> {
        let result = p.query(Query::Explain {
            selector: selector(&format!("{name}.c"), &format!("use_{name}")),
        })?;
        let mut names: Vec<_> = relationships(&result)
            .into_iter()
            .filter(|r| r.relation == "calls" && r.resolution == "resolved")
            .filter_map(|r| r.target.as_ref().map(|t| t.name.to_string()))
            .collect();
        names.sort();
        Ok(names)
    };
    p.build(false)?;
    assert_eq!(targets("b")?, ["from_a", "from_b"]);
    p.write("b.h", "#pragma once\nint from_b(void);\n")?;
    let update = p.build(false)?;
    assert_eq!(targets("a")?, ["from_a", "from_b"]);
    assert_eq!(targets("b")?, ["from_b"]);
    assert_eq!(
        snapshot::normalized_index(&update)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    Ok(())
}

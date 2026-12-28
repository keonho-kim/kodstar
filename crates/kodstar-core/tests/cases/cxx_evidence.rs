// Purpose: 같은 매크로 위치의 개별 호출과 번역 단위별 헤더 근거의 수명을 검증한다.
// Pattern: Integration Test.
// Usage: engine 통합 검사가 실제 호출자, 대상, 증분 결과를 비교한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/macros.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/headers.rs.

use crate::support::*;
use kodstar_core::*;
use std::collections::BTreeSet;

#[test]
fn macro_expansion_preserves_each_direct_callee_and_overload() -> TestResult {
    let p = Project::new()?;
    let code = r#"int left(){return 1;}
int right(){return 2;}
int pick(int){return 3;}
int pick(double){return 4;}
#define STEP(x) (left()+pick(x)+right()+pick(1.0))
#define MAKE(n) int n(){return STEP(3);}
MAKE(generated)
int ordinary(){return STEP(2);}
"#;
    p.write("main.cpp", code)?;
    p.build(false)?;
    for name in ["generated", "ordinary"] {
        let query = p.query(Query::Explain {
            selector: selector("main.cpp", name),
        })?;
        if name == "ordinary" {
            let directive = relationships(&query)
                .into_iter()
                .find(|r| {
                    r.target
                        .as_ref()
                        .is_some_and(|t| t.kind == "macro" && t.name == "STEP")
                })
                .ok_or("missing wrapper reference")?;
            let site = directive.site.span;
            assert_eq!(&code[site.start_byte..site.end_byte], "STEP(2)");
        }
        let calls: Vec<_> = relationships(&query)
            .into_iter()
            .filter(|r| {
                r.relation == "calls"
                    && r.resolution == "resolved"
                    && r.target.as_ref().is_some_and(|t| t.kind == "function")
            })
            .collect();
        let original = if name == "ordinary" {
            "STEP(2)"
        } else {
            "MAKE(generated)"
        };
        assert!(
            calls
                .iter()
                .all(|r| &code[r.site.span.start_byte..r.site.span.end_byte] == original)
        );
        let targets: BTreeSet<_> = calls
            .iter()
            .map(|r| r.target.as_ref().unwrap().name.as_str())
            .collect();
        assert_eq!(targets, BTreeSet::from(["left", "right", "pick"]), "{name}");
        assert!(
            calls
                .iter()
                .all(|r| r.expression == r.target.as_ref().unwrap().name)
        );
        for ty in ["int", "double"] {
            assert!(
                calls
                    .iter()
                    .any(|r| r.target.as_ref().is_some_and(
                        |t| t.name == "pick" && t.signature.contains(&format!(":{ty})"))
                    )),
                "{name}: {calls:?}"
            );
        }
    }
    let refs = p.query(Query::Refs {
        selector: selector("main.cpp", "right"),
    })?;
    let names = relationships(&refs)
        .into_iter()
        .map(|r| r.source.name.as_str())
        .collect::<BTreeSet<_>>();
    assert_eq!(names, BTreeSet::from(["generated", "ordinary"]));
    p.write(
        "main.cpp",
        &code.replace("right()+pick(1.0)", "left()+pick(2.0)"),
    )?;
    let update = p.build(false)?;
    let refs = p.query(Query::Refs {
        selector: selector("main.cpp", "right"),
    })?;
    assert!(relationships(&refs).is_empty());
    assert_eq!(
        snapshot::normalized_index(&update)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn include_contexts_agree_disagree_and_disappear_without_stale_header_proofs() -> TestResult {
    let p = Project::new()?;
    p.write("api.hpp", "#pragma once\ninline int choose(int n){return n;}\ninline double choose(double n){return n;}\ninline int caller(){return choose(ARG);}\n")?;
    let inspect = || -> std::result::Result<Vec<String>, Box<dyn std::error::Error>> {
        let q = p.query(Query::Explain {
            selector: selector("api.hpp", "caller"),
        })?;
        Ok(relationships(&q)
            .into_iter()
            .filter(|r| r.relation == "calls" && r.resolution == "resolved")
            .filter_map(|r| r.target.as_ref().map(|s| s.signature.clone()))
            .collect())
    };
    let first = "#define ARG 3\n#include \"api.hpp\"\n";
    p.write("a.cpp", first)?;
    p.write("b.cpp", first)?;
    p.build(false)?;
    let same = inspect()?;
    assert!(same.len() == 1 && same[0].contains(":int)"), "{same:?}");
    p.write("b.cpp", &first.replace("ARG 3", "ARG 3.5"))?;
    let update = p.build(false)?;
    assert!(inspect()?.is_empty());
    assert_eq!(
        snapshot::normalized_index(&update)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    std::fs::remove_file(p.root.join("a.cpp"))?;
    p.build(false)?;
    let only = inspect()?;
    assert!(only.len() == 1 && only[0].contains(":double)"), "{only:?}");
    std::fs::remove_file(p.root.join("b.cpp"))?;
    p.build(false)?;
    assert!(inspect()?.is_empty());
    Ok(())
}

#[test]
fn direct_header_target_requires_agreement_from_indirect_consumers_too() -> TestResult {
    let p = Project::new()?;
    p.write("apply.hpp", "inline int apply(){return target(1);}\n")?;
    p.write(
        "direct.cpp",
        "int target(int n){return n;}\n#include \"apply.hpp\"\n",
    )?;
    p.write(
        "pointer.cpp",
        "int other(int n){return n+1;}\nint (*target)(int)=other;\n#include \"apply.hpp\"\n",
    )?;
    let results = || -> std::result::Result<Vec<String>, Box<dyn std::error::Error>> {
        let rows = p.query(Query::Explain {
            selector: selector("apply.hpp", "apply"),
        })?;
        Ok(relationships(&rows)
            .into_iter()
            .filter(|r| r.relation == "calls" && r.resolution == "resolved")
            .filter_map(|r| r.target.as_ref().map(|t| t.name.clone()))
            .collect())
    };
    p.build(false)?;
    assert!(results()?.is_empty());
    let q = p.query(Query::Explain {
        selector: selector("apply.hpp", "apply"),
    })?;
    assert!(
        relationships(&q).iter().any(|r| r.resolution == "candidate"
            && r.target
                .as_ref()
                .is_some_and(|s| s.name == "target" && s.file == "direct.cpp")),
        "{:?}",
        q.rows
    );
    let refs = p.query(Query::Refs {
        selector: selector("direct.cpp", "target"),
    })?;
    assert!(
        !relationships(&refs)
            .iter()
            .any(|r| r.source.name == "apply")
    );
    p.write(
        "pointer.cpp",
        "#if __has_include(\"apply.hpp\")\nint other(){return 1;}\n#endif\n",
    )?;
    p.build(false)?;
    assert_eq!(results()?, ["target"]);
    p.write(
        "pointer.cpp",
        "#define target(x) (x)\n#include \"apply.hpp\"\n",
    )?;
    p.build(false)?;
    assert!(results()?.is_empty());
    Ok(())
}

#[test]
fn expansion_keeps_the_guard_and_the_wrapper_reference_even_for_identical_names() -> TestResult {
    let p = Project::new()?;
    p.write("client.cpp","int leaf(int n){return n;}\n#define leaf(x) (leaf)(x)\n#define CALL(x) leaf(x)\nint run(){\n#ifdef FEATURE\nreturn CALL(1);\n#else\nreturn leaf(2);\n#endif\n}\n")?;
    let rows = || {
        p.query(Query::Explain {
            selector: selector("client.cpp", "run"),
        })
    };
    p.build(false)?;
    let output = rows()?;
    let edges = relationships(&output);
    for spelling in ["CALL", "leaf"] {
        assert!(
            edges.iter().any(|r| r
                .target
                .as_ref()
                .is_some_and(|t| t.kind == "macro" && t.name == spelling)
                && r.condition.is_some()
                && r.resolution == "candidate"),
            "{edges:?}"
        );
    }
    let calls: Vec<_> = edges
        .iter()
        .filter(|r| {
            r.relation == "calls"
                && r.target
                    .as_ref()
                    .is_some_and(|t| t.kind == "function" && t.name == "leaf")
        })
        .collect();
    assert_eq!(calls.len(), 2, "{edges:?}");
    assert!(
        calls
            .iter()
            .all(|r| r.condition.is_some() && r.resolution == "candidate")
    );
    assert_ne!(calls[0].condition, calls[1].condition);
    Ok(())
}

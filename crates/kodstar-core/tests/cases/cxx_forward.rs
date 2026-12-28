// Purpose: 전처리 전달 래퍼의 정의 근거와 실제 함수 후보를 구분하고 잘못된 추론을 차단한다.
// Pattern: Integration Test.
// Usage: 엔진 통합 테스트가 컴파일러 보강 없는 C/C++ 헤더를 조회한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/macros/forward.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/macros/lookup.rs.

use crate::support::*;
use kodstar_core::*;

#[test]
fn included_forwarders_keep_macro_evidence_and_only_suggest_the_callee() -> TestResult {
    let p = Project::new()?;
    p.write(
        "forward.h",
        "#define FORWARD(x) sink((x))\n#define ALIAS sink\n",
    )?;
    p.write(
        "client.h",
        "#include \"forward.h\"\n\
         int sink(int x) { return x; }\n\
         int wrapped(void) { return FORWARD(3); }\n\
         int aliased(void) { return ALIAS(4); }\n",
    )?;
    p.build(false)?;
    for (caller, directive) in [("wrapped", "FORWARD"), ("aliased", "ALIAS")] {
        let rows = p.query(Query::Explain {
            selector: selector("client.h", caller),
        })?;
        let edges = relationships(&rows);
        assert!(
            edges
                .iter()
                .any(|e| e.target.as_ref().is_some_and(|target| {
                    target.kind == "macro" && target.name == directive && target.file == "forward.h"
                })),
            "{edges:?}"
        );
        assert!(
            edges.iter().any(|e| {
                e.rule == "native_macro_forward"
                    && e.resolution == "candidate"
                    && e.target
                        .as_ref()
                        .is_some_and(|t| t.kind == "function" && t.name == "sink")
            }),
            "{edges:?}"
        );
    }
    Ok(())
}

#[test]
fn cpp_forwarders_distinguish_empty_and_multiple_parameter_lists() -> TestResult {
    let p = Project::new()?;
    p.write(
        "math.hpp",
        "inline int zero() { return 0; }\n\
         inline int combine(int a, int b) { return a+b; }\n\
         #define EMPTY() zero()\n\
         #define PAIR(a,b) combine( (a), b )\n\
         inline int caller() { return EMPTY() + PAIR(1,2); }\n",
    )?;
    p.build(false)?;
    let rows = p.query(Query::Explain {
        selector: selector("math.hpp", "caller"),
    })?;
    let edges = relationships(&rows);
    for name in ["zero", "combine"] {
        assert!(
            edges.iter().any(|e| {
                e.rule == "native_macro_forward"
                    && e.resolution == "candidate"
                    && e.target.as_ref().is_some_and(|t| t.name == name)
            }),
            "{edges:?}"
        );
    }
    Ok(())
}

#[test]
fn complex_wrong_arity_and_undefined_macros_do_not_forward() -> TestResult {
    let p = Project::new()?;
    p.write(
        "opaque.h",
        "int sink(int x) { return x; }\n\
         int combine(int x, int y) { return x+y; }\n\
         #define REORDER(x,y) combine(y,x)\n\
         #define TWICE(x) combine(x,x)\n\
         #define MODIFY(x) sink(x+1)\n\
         #define PASTE(x) si##nk(x)\n\
         #define WRONG(x) sink(x)\n\
         #define REMOVED(x) sink(x)\n\
         #undef REMOVED\n\
         int caller(void) { return REORDER(1,2) + TWICE(3) + MODIFY(4)\n\
            + PASTE(5) + WRONG(1,2) + REMOVED(6); }\n",
    )?;
    p.build(false)?;
    let rows = p.query(Query::Explain {
        selector: selector("opaque.h", "caller"),
    })?;
    let edges = relationships(&rows);
    assert!(
        edges
            .iter()
            .any(|e| e.target.as_ref().is_some_and(|t| t.kind == "macro")),
        "{edges:?}"
    );
    assert!(
        !edges.iter().any(|e| e.rule == "native_macro_forward"
            || e.target
                .as_ref()
                .is_some_and(|t| matches!(t.name.as_str(), "sink" | "combine" | "REMOVED"))),
        "{edges:?}"
    );
    Ok(())
}

#[test]
fn changing_only_the_replacement_retargets_the_forwarded_candidate() -> TestResult {
    let p = Project::new()?;
    p.write("client.h","#include \"config.h\"\nint a(int n){return n;} int b(int n){return n+1;} int run(void){return SEND(1);}\n")?;
    for name in ["a", "b"] {
        p.write("config.h", &format!("#define SEND(n) {name}(n)\n"))?;
        let report = p.build(false)?;
        let rows = p.query(Query::Explain {
            selector: selector("client.h", "run"),
        })?;
        let actual = relationships(&rows)
            .into_iter()
            .filter_map(|r| {
                if r.rule != "native_macro_forward" {
                    return None;
                }
                Some(r.target.as_ref()?.name.as_str())
            })
            .collect::<Vec<_>>();
        assert_eq!(actual, [name]);
        assert_eq!(
            snapshot::normalized_index(&report)?,
            snapshot::normalized_index(&p.build(true)?)?
        );
    }
    Ok(())
}

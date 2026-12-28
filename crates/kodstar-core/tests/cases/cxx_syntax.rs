// Purpose: C/C++ 구현과 헤더의 구문 해석, 증분 갱신을 검증한다.
// Pattern: Integration Test.
// Usage: engine 통합 테스트가 단일 분석기의 파일별 결과를 확인한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/overloads.rs, crates/kodstar-core/src/application/workspace/settings.rs.

use crate::support::*;
use kodstar_core::*;

#[test]
fn primitive_literals_retarget_but_unknown_arguments_remain_ambiguous() -> TestResult {
    let p = Project::new()?;
    let file = "pick.hpp";
    let code = "int pick(int x){return x;}\ndouble pick(double x){return x;}\nint run(){return pick(5);}\nint general(Unknown v){return pick(v);}\n";
    p.write(file, code)?;
    p.build(false)?;
    for (literal, expected) in [("5", "int"), ("5.5", "double")] {
        if expected == "double" {
            p.write(file, &code.replace("pick(5)", &format!("pick({literal})")))?;
            p.build(false)?;
        }
        let deps = p.query(Query::Explain {
            selector: selector(file, "run"),
        })?;
        let calls = relationships(&deps);
        let calls: Vec<_> = calls.iter().filter(|e| e.relation == "calls").collect();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].resolution, "resolved");
        assert!(
            calls[0]
                .target
                .as_ref()
                .is_some_and(|t| t.signature.contains(expected)),
            "{calls:?}"
        );
    }
    let check_ambiguous = |symbol: &str| -> TestResult {
        let deps = p.query(Query::Explain {
            selector: selector(file, symbol),
        })?;
        let calls = relationships(&deps);
        assert_eq!(
            calls
                .iter()
                .filter(|e| e.relation == "calls" && e.resolution == "ambiguous")
                .count(),
            2,
            "{calls:?}"
        );
        Ok(())
    };
    check_ambiguous("general")?;
    p.write(file,"int pick(int x){return x;}\nint pick(int x,int extra=0){return x+extra;}\nint run(){return pick(1);}")?;
    p.build(false)?;
    check_ambiguous("run")?;
    Ok(())
}

#[test]
fn syntax_include_roots_retain_candidates_without_promoting_them_to_proof() -> TestResult {
    let p = Project::new()?;
    p.write("include/ops.hpp", "inline int operation(){return 3;}")?;
    p.write(
        "src/main.hpp",
        "#include <ops.hpp>\nint run(){return operation();}\n",
    )?;
    p.build(false)?;
    let query = || {
        p.query(Query::Explain {
            selector: selector("src/main.hpp", "run"),
        })
    };
    let deps = query()?;
    assert!(
        relationships(&deps).iter().any(|e| e.relation == "calls"
            && e.resolution == "candidate"
            && e.target
                .as_ref()
                .is_some_and(|t| t.file == "include/ops.hpp")),
        "{:?}",
        deps.rows
    );
    p.write("include/worker.hpp", "struct Worker { void task(); };")?;
    p.write(
        "src/worker-inl.hpp",
        "#include <worker.hpp>\nvoid Worker::task(){}\n",
    )?;
    p.build(false)?;
    let rows = p.query(Query::Symbols {
        file: "include/worker.hpp".into(),
    })?;
    let declaration = rows
        .rows
        .iter()
        .find_map(|r| match r {
            QueryRow::Symbol(s) if s.name == "task" => Some(s),
            _ => None,
        })
        .ok_or("missing declaration")?;
    assert!(declaration.definitions.is_empty(), "{declaration:?}");
    p.write("lib/ops.hpp", "inline int operation(){return 4;}")?;
    p.build(false)?;
    let deps = query()?;
    assert!(
        !relationships(&deps)
            .iter()
            .any(|e| e.relation == "calls" && e.target.is_some())
    );
    Ok(())
}

#[test]
fn simple_wrappers_expose_possible_functions_without_expanding_token_pastes() -> TestResult {
    let p = Project::new()?;
    p.write("ops.h","#define DECLARE(n) int n(void) { return 1; }\nDECLARE(visible)\n#define PREFIX(n) int pre_##n(void){return 2;}\nPREFIX(hidden)\nint caller(void){return visible()+hidden();}\n")?;
    p.build(false)?;
    let rows = p.query(Query::Explain {
        selector: selector("ops.h", "caller"),
    })?;
    let edges = relationships(&rows);
    assert!(
        edges.iter().any(|e| e.resolution == "candidate"
            && e.target.as_ref().is_some_and(|t| t.name == "visible")),
        "{edges:?}"
    );
    assert!(
        !edges
            .iter()
            .any(|e| e.target.as_ref().is_some_and(|t| t.name == "hidden"))
    );
    Ok(())
}

#[test]
fn late_extraction_failure_removes_already_streamed_facts() -> TestResult {
    let p = Project::new()?;
    let config = p.directory.join("small.toml");
    std::fs::write(&config, "fact_batch_bytes = 4096\n")?;
    let mut options = p.options();
    options.config = Some(config);
    let mut source = (0..150)
        .map(|i| format!("int f{i}(void){{return {i};}}\n"))
        .collect::<String>();
    source.push_str(&format!("int {}(void){{return 0;}}\n", "x".repeat(5000)));
    p.write("big.c", &source)?;
    let report = p.engine.init(
        &options,
        InitOptions::default(),
        &Cancellation::default(),
        &mut |_| Ok(()),
    )?;
    assert_eq!(report.coverage.failed_files, 1);
    assert_eq!(report.coverage.symbols, 0);
    p.write("big.c", "int ok(void){return 1;}\n")?;
    let repaired = p.engine.init(
        &options,
        InitOptions::default(),
        &Cancellation::default(),
        &mut |_| Ok(()),
    )?;
    assert_eq!(repaired.coverage.failed_files, 0);
    assert_eq!(repaired.coverage.symbols, 2);
    Ok(())
}

#[test]
fn local_overloads_use_proven_scalar_types_and_defer_conversions() -> TestResult {
    let p = Project::new()?;
    let file = "app.cpp";
    let code = "int pick(int x){return x;} double pick(double x){return x;} double apply(double x){return pick(x);}";
    p.write(file, code)?;
    p.build(false)?;
    for (ty, expected) in [("double", "double"), ("short", "int")] {
        p.write(file, &code.replace("apply(double", &format!("apply({ty}")))?;
        let update = p.build(false)?;
        let result = p.query(Query::Explain {
            selector: selector(file, "apply"),
        })?;
        let calls = relationships(&result)
            .into_iter()
            .filter(|r| r.relation == "calls")
            .collect::<Vec<_>>();
        assert_eq!(calls.len(), 1);
        assert!(
            calls[0].resolution == "resolved"
                && calls[0]
                    .target
                    .as_ref()
                    .is_some_and(|s| s.signature.contains(expected)),
            "{calls:?}"
        );
        assert_eq!(
            snapshot::normalized_index(&update)?,
            snapshot::normalized_index(&p.build(true)?)?
        );
    }
    Ok(())
}

#[test]
fn repaired_template_specialization_retains_both_argument_sites() -> TestResult {
    let p = Project::new()?;
    // Force recovery on a large header with an ambiguous template argument.
    let padding = "_".repeat(8300);
    let source = format!("//{padding}\n")
        + r#"#ifndef TEST_H
#define TEST_H
START_NAMESPACE
namespace detail {
template <typename F, CHECK(sizeof(F::key) > 0 && !FLAG)>
inline auto show(F* input, int) -> Match<F> { return input; }
template <typename F = char, typename Enable = void>
class Buffer : public Array<char> { public: explicit Buffer(F*) {} };
template <typename F>
class Buffer<F, enable_if_t<valid<F>::value>> : public Array<char> {
static void test(Array<char>& arg) { auto& a = static_cast<Buffer&>(arg); a.f(); }
};
}
END_NAMESPACE
#endif
"#;
    p.write("specialize.hpp", &source)?;
    p.build(false)?;
    let result = p.query(Query::Explain {
        selector: selector(
            "specialize.hpp",
            "detail::Buffer<F, enable_if_t<valid<F>::value>>",
        ),
    })?;
    let mut sites: Vec<_> = relationships(&result)
        .into_iter()
        .filter(|edge| edge.relation == "uses_type" && edge.expression == "F")
        .map(|edge| edge.site.span.start_byte)
        .collect();
    sites.sort_unstable();
    assert_eq!(
        sites,
        [
            source.find("F, enable").ok_or("outer type argument")?,
            source.find("F>::value").ok_or("inner type argument")?
        ]
    );
    Ok(())
}

#[test]
fn template_annotations_cannot_promote_calls_after_a_shadowing_redefinition() -> TestResult {
    let p = Project::new()?;
    p.write(
        "main.cpp",
        r#"#include "annotations.hpp"
struct Printer {
    void print() {}
    template<typename T, ENABLE_IF(T::value)> void run() { print(); }
};
"#,
    )?;
    for (body, expected) in [
        ("meta::enable_if_t<(__VA_ARGS__), int> = 0", "resolved"),
        ("typename print", "candidate"),
    ] {
        p.write(
            "annotations.hpp",
            &format!("#define ENABLE_IF(...) {body}\n"),
        )?;
        let report = p.build(false)?;
        let rows = p.query(Query::Explain {
            selector: selector("main.cpp", "Printer::run"),
        })?;
        assert!(
            relationships(&rows).iter().any(|r| r.expression == "print"
                && r.resolution == expected
                && r.target
                    .as_ref()
                    .is_some_and(|s| s.qualified_name == "Printer::print")),
            "{:?}",
            rows.rows
        );
        assert_eq!(
            crate::support::snapshot::normalized_index(&report)?,
            crate::support::snapshot::normalized_index(&p.build(true)?)?
        );
    }
    Ok(())
}

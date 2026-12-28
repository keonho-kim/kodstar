// Purpose: 미확장 매크로의 불확실성이 관계없는 헤더 호출로 퍼지지 않는지 검증한다.
// Pattern: Integration Test.
// Usage: engine이 컴파일러 보강 없는 헤더에서 호출별 증명 수준을 조회한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/macros/mod.rs, crates/kodstar-core/tests/cases/parser_macros.rs.

use crate::support::*;
use kodstar_core::*;

fn check_call(p: &Project, file: &str, caller: &str, callee: &str, resolution: &str) -> TestResult {
    let rows = p.query(Query::Explain {
        selector: selector(file, caller),
    })?;
    let found: Vec<_> = relationships(&rows)
        .into_iter()
        .filter(|edge| {
            edge.relation == "calls"
                && edge
                    .target
                    .as_ref()
                    .is_some_and(|target| target.file == file && target.qualified_name == callee)
        })
        .map(|edge| edge.resolution.as_str())
        .collect();
    assert_eq!(found, [resolution], "{caller}: {:?}", rows.rows);
    Ok(())
}

#[test]
fn unknown_macro_block_affects_only_the_enclosed_call() -> TestResult {
    let p = Project::new()?;
    p.write(
        "blocks.hpp",
        r#"void target() {}
void wrapped() {
    SECTION("nested") { target(); }
}
void plain() { target(); }
"#,
    )?;
    p.build(false)?;
    check_call(&p, "blocks.hpp", "wrapped", "target", "candidate")?;
    check_call(&p, "blocks.hpp", "plain", "target", "resolved")
}

#[test]
fn namespace_macros_preserve_a_unique_member_in_the_same_explicit_class() -> TestResult {
    let p = Project::new()?;
    p.write(
        "logger.hpp",
        r#"BEGIN_NAMESPACE
class Logger {
public:
    void flush() {}
    void write() { flush(); }
};
END_NAMESPACE
"#,
    )?;
    p.build(false)?;
    check_call(
        &p,
        "logger.hpp",
        "Logger::write",
        "Logger::flush",
        "resolved",
    )
}

#[test]
fn later_function_modifier_does_not_affect_an_earlier_direct_call() -> TestResult {
    let p = Project::new()?;
    p.write(
        "api.h",
        r#"int target(void) { return 1; }
int caller(void) { return target(); }
int API_CALL decorated(void) { return 2; }
"#,
    )?;
    p.build(false)?;
    let rows = p.query(Query::Symbols {
        file: "api.h".into(),
    })?;
    assert!(
        rows.rows
            .iter()
            .any(|row| matches!(row, QueryRow::Symbol(s) if s.name == "decorated"))
    );
    check_call(&p, "api.h", "caller", "target", "resolved")
}

#[test]
fn nested_macro_arguments_are_not_unconditional_calls() -> TestResult {
    let p = Project::new()?;
    let file = "evaluation.hpp";
    p.write(
        "flags.hpp",
        "#define STRINGIFY(expr) #expr\n#define IGNORE(expr) 0\n",
    )?;
    p.write(
        file,
        r#"#include "flags.hpp"
int effect() { return 5; }
int wrap(int x) { return x; }
int plain() { return wrap(effect()); }
int unused() { return IGNORE(wrap(effect())); }
const char *label() { return STRINGIFY(effect()); }
"#,
    )?;
    p.build(false)?;
    check_call(&p, file, "plain", "effect", "resolved")?;
    for caller in ["unused", "label"] {
        check_call(&p, file, caller, "effect", "candidate")?;
    }
    p.write(
        "flags.hpp",
        "int IGNORE(int x);\nconst char *STRINGIFY(int x);\n",
    )?;
    let update = p.build(false)?;
    check_call(&p, file, "unused", "effect", "resolved")?;
    assert_eq!(
        snapshot::normalized_index(&update)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn disabled_branches_do_not_define_or_undefine_visible_macros() -> TestResult {
    let p = Project::new()?;
    let file = "flags.h";
    p.write(file,"#if 0\n#define HIDDEN(x) (x)\n#else\n#define ACTIVE(x) (x)\n#endif\n#if 1\n#define KEEP(x) (x)\n#else\n#undef ACTIVE\n#undef KEEP\n#endif\nint check(void){ return HIDDEN(1)+KEEP(2)+ACTIVE(3); }\n")?;
    p.build(false)?;
    let rows = p.query(Query::Explain {
        selector: selector(file, "check"),
    })?;
    let mut names: Vec<_> = relationships(&rows)
        .iter()
        .filter_map(|r| {
            let target = r.target.as_ref()?;
            (target.kind == "macro").then_some((target.name.clone(), r.resolution.clone()))
        })
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            ("ACTIVE".into(), "resolved".into()),
            ("KEEP".into(), "resolved".into())
        ]
    );
    Ok(())
}

#[test]
fn tagged_macro_arguments_require_a_visible_function_macro() -> TestResult {
    let p = Project::new()?;
    p.write("main.c","#include \"queue.h\"\nint leaf(void){return 1;}\nvoid *extract(void *p){return get_item(p, struct Node, hook);}\nint run(void){return leaf();}\n")?;
    for (declaration, partial) in [
        ("#define get_item(p,T,m) ((T *)(p))\n", 0),
        ("", 1),
        ("#define get_item leaf\n", 1),
        ("#define get_item(p,T,m) ((T *)(p))\n", 0),
    ] {
        p.write("queue.h", declaration)?;
        let report = p.build(false)?;
        assert_eq!(report.coverage.failed_files, 0);
        assert_eq!(report.coverage.partial_files, partial, "{declaration}");
        if partial == 0 {
            check_call(&p, "main.c", "run", "leaf", "resolved")?;
        }
        assert_eq!(
            snapshot::normalized_index(&report)?,
            snapshot::normalized_index(&p.build(true)?)?
        );
    }
    Ok(())
}

#[test]
fn comparison_tokens_require_a_function_macro_at_the_call_site() -> TestResult {
    let p = Project::new()?;
    let file = "checks.c";
    let source = "#include \"check.h\"\nint left(void);\nint right(void);\nvoid run(void) { compare(left(), ==, right()); compare(1, <, 2); compare(1, !=, -1); compare(1, <=, 2); compare(2, >, 1); compare(2, >=, 2); }\n";
    p.write(file, source)?;
    let definition = "#define compare(a,op,b) ((a) op (b))\n";
    p.write("check.h", definition)?;
    p.write("checks.cpp", source)?;
    let report = p.build(false)?;
    assert_eq!(report.coverage.partial_files, 0);
    let result = p.query(Query::Explain {
        selector: selector(file, "run"),
    })?;
    let rows = relationships(&result);
    for name in ["compare", "left", "right"] {
        assert!(
            rows.iter().any(|r| r.relation == "calls"
                && r.target.as_ref().is_some_and(|s| s.name == name)
                && &source[r.site.span.start_byte..r.site.span.end_byte] == name),
            "{name}: {rows:?}"
        );
    }
    for (directive, expected) in [("", 2), ("#define compare other\n", 2), (definition, 0)] {
        p.write("check.h", directive)?;
        let update = p.build(false)?;
        assert_eq!(update.coverage.partial_files, expected);
        assert_eq!(
            snapshot::normalized_index(&update)?,
            snapshot::normalized_index(&p.build(true)?)?
        );
    }
    p.write(
        file,
        &format!("{source}#undef compare\nvoid bad(void) {{ compare(2, !=, 3); }}\n"),
    )?;
    assert_eq!(p.build(false)?.coverage.partial_files, 1);
    Ok(())
}

#[test]
fn conditional_comparison_calls_retain_branch_and_original_sites() -> TestResult {
    let p = Project::new()?;
    let source = concat!(
        "#define compare(a,op,b) ((a) op (b))\r\n",
        "int first(void); int second(void);\r\n",
        "int choose(int input) {\r\n",
        "  compare(input, !=, 0);\r\n",
        "  int selected =\r\n",
        "#if MODE\r\n",
        "    first()\r\n",
        "#else\r\n",
        "    second()\r\n",
        "#endif\r\n",
        "    ;\r\n  return selected;\r\n}\r\n"
    );
    p.write("choice.c", source)?;
    let report = p.build(false)?;
    assert_eq!(report.coverage.partial_files, 0);
    let result = p.query(Query::Explain {
        selector: selector("choice.c", "choose"),
    })?;
    let calls = relationships(&result);
    for name in ["first", "second", "compare"] {
        let sites: Vec<_> = calls
            .iter()
            .filter(|r| r.relation == "calls" && r.expression == name)
            .map(|r| &source[r.site.span.start_byte..r.site.span.end_byte])
            .collect();
        assert_eq!(sites, [name], "{calls:?}");
    }
    Ok(())
}

#[test]
fn header_changes_control_certainty_only_inside_generated_function_bodies() -> TestResult {
    let p = Project::new()?;
    let file = "tasks.c";
    p.write(file,"#include \"tasks.h\"\nint helper(void){return 1;}\nTASK(first) {return helper();}\nint other(void){return helper();}\n")?;
    for (definition, confidence) in [
        (
            "#define TASK(n) int run_##n(void); int run_##n(void)\n",
            "resolved",
        ),
        (
            "#define TASK(n) int run_##n(void) { int helper = 0;\n",
            "candidate",
        ),
        (
            "#define TASK(n) int run_##n(void)\n#undef TASK\n",
            "candidate",
        ),
    ] {
        p.write("tasks.h", definition)?;
        let report = p.build(false)?;
        check_call(&p, file, "TASK: first", "helper", confidence)?;
        check_call(&p, file, "other", "helper", "resolved")?;
        assert_eq!(
            snapshot::normalized_index(&report)?,
            snapshot::normalized_index(&p.build(true)?)?
        );
    }
    Ok(())
}

#[test]
fn a_wrapped_function_needs_a_header_proof_in_both_branches() -> TestResult {
    let p = Project::new()?;
    let header = r#"#ifndef API_GUARD
#define API_GUARD
#define BASE(n) int invoke_##n(void)
#ifdef EXTRA
#define TASK(n) int invoke_##n(void); \
 int invoke_##n##_other(void) { return invoke_##n(); } \
 int invoke_##n(void)
#else
#define TASK(n) BASE(n)
#endif
#endif
"#;
    let code =
        "#include \"api.h\"\nstatic int helper(void){return 1;}\nTASK(first) {return helper();}\n";
    p.write("run.c", code)?;
    for (text, certainty) in [
        (header.to_owned(), "resolved"),
        (
            header.replace("BASE(n)\n#endif", "unknown(n)\n#endif"),
            "candidate",
        ),
        (format!("{header}#undef BASE\n"), "candidate"),
        (
            header.replace("int invoke_##n##_other(void)", "int other(int helper)"),
            "candidate",
        ),
    ] {
        p.write("api.h", &text)?;
        let report = p.build(false)?;
        check_call(&p, "run.c", "TASK: first", "helper", certainty)?;
        assert_eq!(
            snapshot::normalized_index(&report)?,
            snapshot::normalized_index(&p.build(true)?)?
        );
    }
    Ok(())
}

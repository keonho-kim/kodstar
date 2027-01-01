// Purpose: 검증된 대체문과 불확실한 헤더·구조적 매크로를 구분한다.
// Pattern: Integration Test.
// Usage: engine 테스트가 전체·증분 인덱스와 중첩 참조를 비교한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/preprocessor/mod.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/macros/expansion.rs.

use crate::support::*;
use kodstar_core::*;

#[test]
fn nested_header_expansion_tracks_pastes_and_invalidates_on_header_edits() -> TestResult {
    let p = Project::new()?;
    p.write(
        "macros.hpp",
        r#"#pragma once
#define CAT_RAW(left,right) left ## right
#define CAT(left,right) CAT_RAW(left,right)
#define REGISTER(slot, ...) static void slot()
#define TEST_CASE(...) REGISTER(CAT(test_,entry),__VA_ARGS__)
#define WHEN(expr) if (expr)
#define CONDITIONAL(expr) WHEN(expr)
"#,
    )?;
    p.write(
        "case.cpp",
        r#"#include "macros.hpp"
TEST_CASE("case, one","[tag]") { CONDITIONAL(1) { int x=1; } }
"#,
    )?;
    let first = p.build(false)?;
    assert_eq!(
        first.coverage.fragment_files + first.coverage.partial_files,
        0
    );
    for name in ["REGISTER", "CAT_RAW", "WHEN"] {
        let refs = p.query(Query::Refs {
            selector: selector("macros.hpp", name),
        })?;
        assert!(
            relationships(&refs)
                .iter()
                .any(|e| e.rule == "native_macro_expansion" && e.source.file == "case.cpp"),
            "{name} {:?}",
            refs.rows
        );
    }
    p.write(
        "macros.hpp",
        "#define TEST_CASE(...) LOOP(__VA_ARGS__)\n#define LOOP(...) TEST_CASE(__VA_ARGS__)\n",
    )?;
    let changed = p.build(false)?;
    assert!(changed.coverage.fragment_files > 0);
    assert_eq!(
        snapshot::normalized_index(&changed)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn conditional_undef_and_invalid_paste_cannot_certify_a_macro_scope() -> TestResult {
    let p = Project::new()?;
    p.write(
        "case.cpp",
        "#include \"defs.hpp\"\nTEST_CASE(\"test\") { int v=1; }\n",
    )?;
    for header in [
        "#define TEST_CASE(...) static void named()\n#if HIDE\n#undef TEST_CASE\n#endif\n",
        "#define TEST_CASE(x) static void x ## + ()\n",
        "#if CHOICE\n#define TEST_CASE(...) static void first()\n#else\n#define TEST_CASE(...) namespace open {\n#endif\n",
    ] {
        p.write("defs.hpp", header)?;
        assert!(p.build(false)?.coverage.fragment_files > 0, "{header}");
    }
    Ok(())
}

#[test]
fn header_inherits_only_the_prefix_shared_by_its_consumers() -> TestResult {
    let p = Project::new()?;
    p.write("body.h", "LIB_API int work(void) { return 1; }\n")?;
    p.write(
        "consumer.c",
        "#define LIB_API inline\n#include \"body.h\"\n#undef LIB_API\n",
    )?;
    let first = p.build(false)?;
    assert_eq!(first.coverage.fragment_files, 0);
    let rows = p.query(Query::Explain {
        selector: selector("body.h", "work"),
    })?;
    assert!(
        relationships(&rows)
            .iter()
            .any(|edge| edge.resolution == "candidate"
                && edge
                    .target
                    .as_ref()
                    .is_some_and(|t| t.file == "consumer.c" && t.name == "LIB_API")),
        "{:?}",
        rows.rows
    );
    p.write("other.c", "#include \"body.h\"\n#define LIB_API inline\n")?;
    let changed = p.build(false)?;
    assert_eq!(changed.coverage.fragment_files, 1);
    assert_eq!(
        snapshot::normalized_index(&changed)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    p.write(
        "body.h",
        "#undef LIB_API\nLIB_API int work(void) { return 1; }\n",
    )?;
    assert_eq!(p.build(false)?.coverage.fragment_files, 1);
    Ok(())
}

#[test]
fn generated_tables_require_a_matching_initializer_and_end() -> TestResult {
    let p = Project::new()?;
    p.write(
        "tables.h",
        r#"#define TABLE_START int values[][2] = {
#define ROW(a,b) {a,b},
#define TABLE_END {0,0} };
"#,
    )?;
    let code = "#include \"tables.h\"\nTABLE_START\nROW(1,2)\nROW(3,4)\n";
    p.write("table.c", &format!("{code}TABLE_END\n"))?;
    let built = p.build(false)?;
    assert_eq!(built.coverage.fragment_files, 0, "{:?}", p.doctor()?.rows);
    p.write("table.c", code)?;
    let open = p.build(false)?;
    assert!(open.coverage.fragment_files + open.coverage.partial_files > 0);
    Ok(())
}

#[test]
fn expanded_fragments_use_the_enclosing_grammar_and_source_terminator() -> TestResult {
    let p = Project::new()?;
    p.write("macros.h", "#define ITEM(name,x) name = ((x) + 1)\n#define LOCAL __thread\n#define SEND(x) x\n#define PROTO(x) static x\n")?;
    p.write(
        "api.c",
        r#"#include "macros.h"
enum code { ITEM(FIRST,1), ITEM(LAST,2) };
PROTO(void task(int));
LOCAL int slot;
void task(int n) {
  SEND(const int value = 1);
}
"#,
    )?;
    let indexed = p.build(false)?;
    assert_eq!(
        indexed.coverage.fragment_files + indexed.coverage.partial_files,
        0
    );
    p.write("macros.h", "#define ITEM(name,x) name = (x + )\n#define LOCAL __thread\n#define SEND(x) x\n#define PROTO(x) static x\n")?;
    let changed = p.build(false)?;
    assert!(changed.coverage.fragment_files > 0);
    assert_eq!(
        snapshot::normalized_index(&changed)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn all_expansions_of_one_callback_share_its_definition() -> TestResult {
    let p = Project::new()?;
    p.write("ops.h", "#if OPTION\n#define VAL(x) x\n#else\n#define VAL(x) (x+1)\n#endif\n#define RUN() if (VAL(1)+VAL(2)+VAL(3)+VAL(4)+VAL(5)+VAL(6))\n")?;
    p.write(
        "main.c",
        "#include \"ops.h\"\nvoid f(void){ RUN() { return; } }\n",
    )?;
    let first = p.build(false)?;
    assert_eq!(
        first.coverage.fragment_files + first.coverage.partial_files,
        0
    );
    p.write("ops.h", "#if OPTION\n#define VAL(x) x\n#else\n#define VAL(x) x +\n#endif\n#define RUN() if (VAL(1)+VAL(2)+VAL(3)+VAL(4)+VAL(5)+VAL(6))\n")?;
    let changed = p.build(false)?;
    assert!(changed.coverage.fragment_files > 0);
    assert_eq!(
        snapshot::normalized_index(&changed)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn a_local_definition_after_a_conditional_header_reset_controls_nested_expansion() -> TestResult {
    let p = Project::new()?;
    p.write(
        "rows.h",
        r#"#define MAP(F) F(1) F(2)
#define ITEM(n) tag ## n,
#undef ITEM
"#,
    )?;
    p.write(
        "main.c",
        r#"#include "rows.h"
#if OPTIONAL
#include "rows.h"
#endif
#define ITEM(n) case n: return;
void f(int n) { switch(n) {
  MAP(ITEM)
  default: break;
} }
"#,
    )?;
    let first = p.build(false)?;
    assert_eq!(
        first.coverage.fragment_files + first.coverage.partial_files,
        0,
        "{:?}",
        p.doctor()?.rows
    );
    Ok(())
}

#[test]
fn library_syntax_requires_an_earlier_header_and_no_local_override() -> TestResult {
    let p = Project::new()?;
    p.write("bridge.h", "#include <catch2/catch_test_macros.hpp>\n")?;
    let body = "TEST_CASE(\"inventory\") { int checked=1; }\n";
    for (prefix, suffix, modeled) in [
        ("", "#include \"bridge.h\"\n", false),
        ("#include \"bridge.h\"\n", "", true),
        ("#include \"bridge.h\"\n#undef TEST_CASE\n", "", false),
        (
            "#include \"bridge.h\"\n#define TEST_CASE(x) namespace unsafe {\n",
            "",
            false,
        ),
    ] {
        p.write("source.cpp", &format!("{prefix}{body}{suffix}"))?;
        let changed = p.build(false)?;
        assert_eq!(
            changed.coverage.modeled_macro_files,
            u64::from(modeled),
            "{prefix:?}"
        );
        assert_eq!(changed.coverage.fragment_files, u64::from(!modeled));
        if modeled {
            let rows = p.query(Query::Explain {
                selector: selector("source.cpp", "TEST_CASE: inventory"),
            })?;
            assert!(
                relationships(&rows)
                    .iter()
                    .any(|e| e.rule == "native_header_contract"
                        && e.resolution == "candidate"
                        && e.external.is_some()),
                "{:?}",
                rows.rows
            );
        }
        assert_eq!(
            snapshot::normalized_index(&changed)?,
            snapshot::normalized_index(&p.build(true)?)?
        );
    }
    Ok(())
}

#[test]
fn complementary_exception_macros_must_agree_under_each_guard() -> TestResult {
    let p = Project::new()?;
    let valid = "#ifdef WIN\n#define ENTER __try {\n#define LEAVE(x) } __except(1) { x }\n#else\n#define ENTER\n#define LEAVE(x)\n#endif\n";
    p.write(
        "site.c",
        "#include \"exceptions.h\"\nint f(void){int n=0; ENTER { n++; } LEAVE(n=5;) return n;}\n",
    )?;
    p.write("exceptions.h", valid)?;
    let initial = p.build(false)?;
    assert_eq!(initial.coverage.fragment_files, 0);
    p.write("exceptions.h", &valid.replace("} __except(1) { x }", "x"))?;
    let changed = p.build(false)?;
    assert!(changed.coverage.fragment_files > 0);
    assert_eq!(
        snapshot::normalized_index(&changed)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn header_contracts_preserve_operands_without_guessing_a_runtime_call() -> TestResult {
    let p = Project::new()?;
    p.write(
        "case.cpp",
        "#include <gtest/gtest.h>\nclass Fixture {};\nTEST_F(Fixture, Finds) { int value=1; }\n",
    )?;
    p.build(false)?;
    let refs = p.query(Query::Refs {
        selector: selector("case.cpp", "Fixture"),
    })?;
    assert!(
        relationships(&refs)
            .iter()
            .any(|r| r.rule == "native_macro_operand"
                && r.resolution == "inferred"
                && r.site.span.line == 3)
    );
    let rows = p.query(Query::Explain {
        selector: selector("case.cpp", "TEST_F: Fixture.Finds"),
    })?;
    let edge = relationships(&rows)
        .into_iter()
        .find(|r| r.rule == "native_header_contract")
        .ok_or("missing fixture registration")?;
    let json = serde_json::to_value(edge)?;
    assert_eq!(json["macro_effect"]["fixture"], "Fixture");
    assert_eq!(json["macro_effect"]["kind"], "register_test");
    assert_eq!(json["resolution"], "candidate");
    p.write("case.cpp", "#include <gtest/gtest.h>\nclass Fixture {};\n#undef TEST_F\n#define TEST_F(A,B) void B()\nTEST_F(Fixture, Finds) { int value=1; }\n")?;
    let changed = p.build(false)?;
    let refs = p.query(Query::Refs {
        selector: selector("case.cpp", "Fixture"),
    })?;
    assert!(
        !relationships(&refs)
            .iter()
            .any(|r| r.rule == "native_macro_operand")
    );
    assert_eq!(
        snapshot::normalized_index(&changed)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn queue_element_edit_retargets_the_inferred_dependency() -> TestResult {
    let p = Project::new()?;
    for element in ["Entry", "Other"] {
        p.write("list.c",&format!("#include <sys/queue.h>\nstruct Entry {{int x;}};\nstruct Other {{int y;}};\nstruct Group {{LIST_HEAD(nodes, {element}) list;}};\n"))?;
        let built = p.build(false)?;
        let result = p.query(Query::Explain {
            selector: selector("list.c", "Group"),
        })?;
        let targets = relationships(&result)
            .into_iter()
            .filter(|r| r.rule == "native_macro_operand")
            .filter_map(|r| r.target.as_ref().map(|s| s.name.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(targets, [element]);
        assert_eq!(
            snapshot::normalized_index(&built)?,
            snapshot::normalized_index(&p.build(true)?)?
        );
    }
    Ok(())
}

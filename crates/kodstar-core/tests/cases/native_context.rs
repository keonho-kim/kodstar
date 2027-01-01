// Purpose: C/C++ 선언, 매크로 가시성과 파일별 병렬 해석 결과를 검증한다.
// Pattern: Integration Test.
// Usage: engine 통합 검사가 호출 위치 및 해석 결과를 확인.
// Related: crates/kodstar-core/tests/support/mod.rs, crates/kodstar-core/tests/engine.rs.

use crate::support::*;
use kodstar_core::*;

fn native_call(p: &Project, file: &str) -> TestResult {
    let rows = p.query(Query::Explain {
        selector: selector(file, "caller"),
    })?;
    assert!(
        relationships(&rows).iter().any(|r| r.relation == "calls"
            && r.resolution == "resolved"
            && r.target.as_ref().is_some_and(|t| t.name == "leaf")),
        "{rows:?}"
    );
    Ok(())
}

#[test]
fn native_work_does_not_depend_on_fact_transport_batch_size() -> TestResult {
    let p = Project::new()?;
    p.write(
        "main.cpp",
        &format!(
            "#include <stddef.h>\nint values[]={{ {} }};int leaf(int n){{return n;}}int caller(){{return leaf(1);}}",
            "1,".repeat(70000)
        ),
    )?;
    for size in [1048576, 4194304] {
        let config = p.directory.join("analysis.toml");
        std::fs::write(&config, format!("fact_batch_bytes={size}\n"))?;
        let mut options = p.options();
        options.config = Some(config);
        let report = p.engine.init(
            &options,
            InitOptions {
                full: true,
                ..InitOptions::default()
            },
            &Cancellation::default(),
            &mut |_| Ok(()),
        )?;
        assert_eq!(report.coverage.failed_files, 0);
        native_call(&p, "main.cpp")?;
    }
    Ok(())
}

#[test]
fn local_prototype_and_definition_require_exact_parameter_evidence() -> TestResult {
    let p = Project::new()?;
    let exact = "int leaf(int x); int leaf(int value){return value;} int caller(){return leaf(2);}";
    for src in [
        exact.to_owned(),
        exact.replace("leaf(2)", "leaf(2.5)"),
        exact.to_owned(),
    ] {
        p.write("main.cpp", &src)?;
        let report = p.build(false)?;

        let rows = p.query(Query::Explain {
            selector: selector("main.cpp", "caller"),
        })?;
        let calls: Vec<_> = relationships(&rows)
            .into_iter()
            .filter(|e| e.relation == "calls")
            .collect();
        assert_eq!(calls.len(), 1, "{:?}", rows.rows);
        assert_eq!(calls[0].resolution, "resolved");
        let target = calls[0].target.as_ref().ok_or("missing callee")?;
        assert_eq!(target.name, "leaf");
        assert_eq!(target.definitions.len(), 2);
        let current = snapshot::normalized_index(&report)?;
        assert_eq!(current, snapshot::normalized_index(&p.build(true)?)?);
    }
    Ok(())
}

#[test]
fn missing_type_macro_is_not_resolved_as_an_ordinary_function() -> TestResult {
    let p = Project::new()?;
    p.write("api.h", "int pick(int n);\n")?;
    p.write(
        "use.c",
        "#include \"api.h\"\nint call(void) { return pick(char *); }\n",
    )?;
    let report = p.build(false)?;
    assert_eq!(report.coverage.partial_files, 1);
    let rows = p.query(Query::Explain {
        selector: selector("use.c", "call"),
    })?;
    assert!(
        relationships(&rows).iter().any(|r| r.expression == "pick"
            && r.rule == "native_macro_syntax"
            && r.target.is_none()),
        "{:?}",
        rows.rows
    );
    p.write("api.h", "#define pick(T) sizeof(T)\n")?;
    let report = p.build(false)?;
    assert_eq!(report.coverage.partial_files, 0);
    let rows = p.query(Query::Explain {
        selector: selector("use.c", "call"),
    })?;
    assert!(relationships(&rows).iter().any(|r|r.expression=="pick" && r.target.as_ref().is_some_and(|t|t.kind=="macro")));
    assert_eq!(
        snapshot::normalized_index(&report)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn conditional_macro_blocks_and_array_values_preserve_names_and_calls() -> TestResult {
    let p = Project::new()?;
    let file = "groups.cpp";
    p.write(
        file,
        r#"#define LEVELS {"first", "last"}
namespace log {
    static const char *labels[] LEVELS;
}
void work() {}
#if CONFIG
TEST_CASE("conditional") { BENCH("trial")(mock::Timer timer) { work(); }; }
#endif
void run() { CHECKED_IF(true) return; else work(); }
"#,
    )?;
    let report = p.build(false)?;
    assert_eq!(report.coverage.partial_files, 0);
    let rows = p.query(Query::Symbols { file: file.into() })?;
    assert!(rows.rows.iter().any(
        |r| matches!(r,QueryRow::Symbol(s) if s.qualified_name=="log::labels" && s.kind=="field")
    ));
    for caller in ["run", "TEST_CASE: conditional"] {
        let calls = p.query(Query::Explain {
            selector: selector(file, caller),
        })?;
        assert!(
            relationships(&calls)
                .iter()
                .any(|r| r.expression == "work" && r.relation == "calls"),
            "{:?}",
            calls.rows
        );
    }
    Ok(())
}

#[test]
fn interleaved_headers_give_the_same_member_targets_on_each_worker() -> TestResult {
    let p = Project::new()?;
    for i in 0..5 {
        let name = format!("api{i}.hpp");
        let src = format!(
            "#pragma once\nnamespace api{i} {{ struct Item {{ int value(); }}; int lookup(Item& x) {{ return x.value(); }} }}\n"
        );
        p.write(&name, &src)?;
        let calls = "lookup(item);\n".repeat(840);
        let code = format!(
            "#include \"{name}\"\nnamespace api{i} {{ void run(Item& item){{ {calls} }} }}\n"
        );
        p.write(&format!("impl{i}.cpp"), &code)?;
    }
    let run = |jobs| {
        let mut opts = p.options();
        opts.overrides.jobs = Some(jobs);
        p.engine.init(
            &opts,
            InitOptions {
                full: true,
                ..InitOptions::default()
            },
            &Cancellation::default(),
            &mut |_| Ok(()),
        )
    };
    let mut counts = Vec::new();
    for jobs in [1, 4] {
        let report = run(jobs)?;
        assert_eq!(
            report.coverage.failed_files + report.coverage.partial_files,
            0
        );
        counts.push(report.coverage.relationships);
        for i in 0..5 {
            let rows = p.query(Query::Explain {
                selector: selector(&format!("impl{i}.cpp"), &format!("api{i}::run")),
            })?;
            let calls = relationships(&rows);
            let own = format!("api{i}.hpp");
            let mut matches = calls
                .iter()
                .filter(|r| r.relation == "calls" && r.expression == "lookup")
                .peekable();
            assert!(matches.peek().is_some());
            assert!(matches.all(|r| r.target.as_ref().is_some_and(|s| s.file == own)));
        }
    }
    assert_eq!(counts[0], counts[1]);
    Ok(())
}

#[test]
fn initializer_tokens_follow_object_definitions_and_undef() -> TestResult {
    let p = Project::new()?;
    let file = "table.c";
    p.write(
        file,
        concat!(
            "#include \"table.h\"\n",
            "void fill(void){ int entries[]={1, END_ITEM}; }\n",
            "#undef END_ITEM\nvoid other(void){ int entries[]={END_ITEM}; }\n"
        ),
    )?;
    for (definition, visible) in [
        ("#define END_ITEM 0\n", true),
        ("#define END_ITEM(x) x\n", false),
        ("#define END_ITEM {0}\n", true),
        ("", false),
    ] {
        p.write("table.h", definition)?;
        let report = p.build(false)?;
        for (caller, expected) in [("fill", visible), ("other", false)] {
            let rows = p.query(Query::Explain {
                selector: selector(file, caller),
            })?;
            assert_eq!(
                relationships(&rows)
                    .iter()
                    .any(|r| r.relation == "references"
                        && r.target
                            .as_ref()
                            .is_some_and(|s| s.name == "END_ITEM" && s.kind == "macro")),
                expected,
                "{caller} {definition} {:?}",
                rows.rows
            );
        }
        assert_eq!(
            snapshot::normalized_index(&report)?,
            snapshot::normalized_index(&p.build(true)?)?
        );
    }
    Ok(())
}

#[test]
fn discarded_value_recovery_preserves_calls_and_tracks_original_line() -> TestResult {
    let p = Project::new()?;
    let file = "discard.c";
    let source = concat!(
        "void trace(void) {}\nvoid run(int value) {\n",
        "#if ENABLED\ntrace();\n#else\n",
        "  (void)value)\n  (void)value;\n  trace();\n#endif\n}\n"
    );
    for (text, line) in [
        (source.to_owned(), Some(6)),
        (source.replace("(void)value)", "(void)value;"), None),
        (source.replace("  (void)value;\n", "\n"), Some(6)),
        (
            source.replace("(void)value)", "(void)value) // unused"),
            Some(6),
        ),
        (source.to_owned(), Some(6)),
    ] {
        p.write(file, &text)?;
        let report = p.build(false)?;
        assert_eq!(report.coverage.partial_files, 0);
        let mut diagnostics = Collected::default();
        p.engine.execute(
            &p.options(),
            Command::Status {
                doctor: true,
                refresh: Refresh::None,
            },
            &Cancellation::default(),
            &mut diagnostics,
        )?;
        let repaired = diagnostics.rows.iter().find_map(|r| match r {
            QueryRow::Diagnostic(d) if d.code == "source_syntax_recovered" => d.line,
            _ => None,
        });
        assert_eq!(repaired, line);
        let rows = p.query(Query::Explain {
            selector: selector(file, "run"),
        })?;
        let sites: std::collections::BTreeSet<_> = relationships(&rows)
            .iter()
            .filter(|e| {
                e.relation == "calls" && e.target.as_ref().is_some_and(|s| s.name == "trace")
            })
            .map(|e| e.site.span.line)
            .collect();
        assert_eq!(sites, [4, 8].into_iter().collect());
        assert_eq!(
            snapshot::normalized_index(&report)?,
            snapshot::normalized_index(&p.build(true)?)?
        );
    }
    p.write(file, &source.replace("(void)value)", "(void)work(value))"))?;
    assert_eq!(p.build(false)?.coverage.partial_files, 1);
    Ok(())
}

#[test]
fn external_pointer_macro_keeps_its_site_and_never_invents_a_definition() -> TestResult {
    let p = Project::new()?;
    let file = "use.c";
    let source = concat!(
        "#include <sdk_tables.h>\n",
        "int index_for(void){return 1;}\n",
        "void *fetch(void *table) { return SDK_ARRAY_AT(table, index_for(), char *); }\n",
    );
    p.write(file, source)?;
    let report = p.build(false)?;
    assert_eq!(report.coverage.partial_files, 0);
    assert_eq!(report.coverage.fragment_files, 1);
    let rows = p.query(Query::Explain {
        selector: selector(file, "fetch"),
    })?;
    let calls = relationships(&rows);
    assert!(
        calls.iter().any(|e| e.resolution == "candidate"
            && e.site.span.line == 3
            && e.target.is_none()
            && e.external.as_deref() == Some("macro:SDK_ARRAY_AT")),
        "{:?}",
        rows.rows
    );
    assert!(
        calls
            .iter()
            .any(|e| e.expression == "index_for" && e.resolution == "candidate")
    );
    // A missing definition before the include must not suppress a
    // separate external candidate after the header at another site.
    p.write(
        file,
        &format!("void *before(void *p){{ return SDK_ARRAY_AT(p,0,char *); }}\n{source}"),
    )?;
    let mixed = p.build(false)?;
    assert_eq!(mixed.coverage.partial_files, 1);
    assert_eq!(mixed.coverage.fragment_files, 1);
    p.write(file, &format!("{source}#undef SDK_ARRAY_AT\n"))?;
    assert_eq!(p.build(false)?.coverage.partial_files, 0);
    for spelling in [
        "<other.h>",
        "<sdk_tables/other.h>",
        "\"sdk_tables.h\"",
        "<sdk_tables.h>\n#undef SDK_ARRAY_AT",
        "<sdk_tables.h>\nint SDK_ARRAY_AT(int);",
    ] {
        p.write(file, &source.replace("<sdk_tables.h>", spelling))?;
        assert_eq!(p.build(false)?.coverage.partial_files, 1, "{spelling}");
    }
    p.write(file, source)?;
    p.write(
        "include/sdk_tables.h",
        "#define SDK_ARRAY_AT(a,i,T) ((T)(a))[i]\n",
    )?;
    let report = p.build(false)?;
    assert_eq!(report.coverage.partial_files, 0);
    let rows = p.query(Query::Explain {
        selector: selector(file, "fetch"),
    })?;
    assert!(relationships(&rows).iter().any(|e| {
        e.target
            .as_ref()
            .is_some_and(|s| s.name == "SDK_ARRAY_AT" && s.kind == "macro")
    }));
    assert_eq!(
        snapshot::normalized_index(&report)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn declaration_specifiers_require_visible_binding_safe_replacements() -> TestResult {
    for extension in ["c", "cpp"] {
        let p = Project::new()?;
        p.write(&format!("client.{extension}"),"#include \"api.h\"\nLIB_API int leaf(void) { return 3; }\nint caller(void){return leaf();}\n")?;
        for (definition, unknown) in [
            (
                "#define LIB_API __attribute__((visibility(\"default\")))",
                false,
            ),
            ("#define LIB_API struct Shadow", true),
            ("#define LIB_API inline\n#undef LIB_API", true),
            ("#define LIB_API", false),
        ] {
            p.write("api.h", &format!("{definition}\n"))?;
            p.build(false)?;
            let rows = p.doctor()?;
            assert_eq!(
                rows.rows.iter().any(
                    |r| matches!(r,QueryRow::Diagnostic(d) if d.code=="unexpanded_native_macros")
                ),
                unknown,
                "{extension} {definition} {:?}",
                rows.rows
            );
        }
    }
    Ok(())
}

#[test]
fn cmake_include_hints_bind_balanced_blocks_and_reject_colliding_roots() -> TestResult {
    let p = Project::new()?;
    p.write("CMakeLists.txt", "project(sample)\n")?;
    p.write(
        "tests/CMakeLists.txt",
        r#"# include_directories(../unrelated)
target_include_directories(sample PRIVATE
    "${PROJECT_SOURCE_DIR}/shared"
    "${CMAKE_CURRENT_SOURCE_DIR}/../unrelated")
"#,
    )?;
    p.write(
        "shared/scope.h",
        "#define BEGIN_GROUP {\n#define END_GROUP }\n",
    )?;
    p.write(
        "tests/sample.c",
        "#include \"scope.h\"\nint work(void) {\nBEGIN_GROUP\nreturn 1;\nEND_GROUP\n}\n",
    )?;
    p.build(false)?;
    let result = p.query(Query::Explain {
        selector: selector("tests/sample.c", "work"),
    })?;
    assert!(
        relationships(&result).iter().any(|r| r
            .target
            .as_ref()
            .is_some_and(|t| t.file == "shared/scope.h")),
        "{:?}",
        result.rows
    );
    assert_eq!(p.build(false)?.coverage.fragment_files, 0);
    p.write("unrelated/scope.h", "#define BEGIN_GROUP int shadow;\n")?;
    assert!(p.build(false)?.coverage.fragment_files > 0);
    Ok(())
}

#[test]
fn numeric_guard_requires_a_live_definition_after_header_edits() -> TestResult {
    let p = Project::new()?;
    p.write("options.h", "#define WIDTH 3\n")?;
    p.write("client.c","#include \"options.h\"\nint client(void){\n#if WIDTH != 3\ninvalid source in other configuration\n#endif\nreturn 0;\n}\n")?;
    assert_eq!(p.build(false)?.coverage.partial_files, 0);
    p.write("options.h", "#define WIDTH 4\n")?;
    assert_eq!(p.build(false)?.coverage.partial_files, 1);
    p.write("options.h", "#define WIDTH 3\n")?;
    assert_eq!(p.build(false)?.coverage.partial_files, 0);
    Ok(())
}

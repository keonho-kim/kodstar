// Purpose: native 선언 근거·헤더 소유 문맥과 enum 매크로의 원문 위치 검증.
// Pattern: Integration Test.
// Usage: engine 테스트에서 외부 compiler·프로젝트 빌드 없이 실행.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/macros.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/headers.rs.

use crate::support::{snapshot::normalized_index, *};
use kodstar_core::*;

#[test]
fn enum_maps_and_prototype_wrappers_keep_real_definitions() -> TestResult {
    for (file, source, names) in [
        (
            "main.c",
            "#define VALUES(X) X(READY) X(DONE)\n#define ENUM(N) N,\nenum State { VALUES(ENUM) LAST };\n#define PROTO(args) args\nint target PROTO((int value));\nint caller(void) { return target(READY); }\n",
            vec!["READY", "DONE", "target", "caller"],
        ),
        (
            "main.cpp",
            "#define VALUES(X) X(READY) X(DONE)\n#define ENUM(N) N,\nenum class State { VALUES(ENUM) LAST };\nint caller() { return static_cast<int>(State::READY); }\n",
            vec!["READY", "DONE", "caller"],
        ),
    ] {
        let p = Project::new()?;
        p.write(file, source)?;
        let report = p.build(false)?;
        assert_eq!(report.coverage.failed_files, 0, "{file}");
        let rows = p.query(Query::Symbols { file: file.into() })?;
        for name in names {
            assert!(
                rows.rows
                    .iter()
                    .any(|r| matches!(r, QueryRow::Symbol(s) if s.name == name)),
                "missing {name} in {file}"
            );
        }
        let actual = normalized_index(&report)?;
        assert_eq!(actual, normalized_index(&p.build(true)?)?);
    }
    Ok(())
}

#[test]
fn inline_header_uses_a_proven_owner_and_invalidates_when_that_owner_changes() -> TestResult {
    let p = Project::new()?;
    p.write(
        "include/api.h",
        "#pragma once\nstatic inline int target(void) { return 1; }\n#include \"api-inl.h\"\n",
    )?;
    let inline = format!(
        "/*{}*/\nstatic inline int caller(void) {{ return target(); }}\n",
        "padding".repeat(100)
    );
    p.write("include/api-inl.h", &inline)?;
    let first = p.build(false)?;
    assert_eq!(first.coverage.failed_files, 0);
    let rows = p.query(Query::Deps {
        selector: selector("include/api-inl.h", "caller"),
    })?;
    let edges = relationships(&rows);
    let call = edges
        .iter()
        .find(|r| r.target.as_ref().is_some_and(|s| s.name == "target"))
        .ok_or("owned header call")?;
    assert_eq!(
        &inline.as_bytes()[call.site.span.start_byte..call.site.span.end_byte],
        b"target"
    );
    p.write(
        "include/api.h",
        "#pragma once\nstatic inline int target(void) { return 1; }\n",
    )?;
    let changed = p.build(false)?;
    let rows = p.query(Query::Deps {
        selector: selector("include/api-inl.h", "caller"),
    })?;
    assert!(
        !relationships(&rows)
            .iter()
            .any(|r| r.target.as_ref().is_some_and(|s| s.name == "target"))
    );
    let actual = normalized_index(&changed)?;
    assert_eq!(actual, normalized_index(&p.build(true)?)?);
    Ok(())
}

#[test]
fn local_enum_generators_keep_source_sites_and_stop_at_undef() -> TestResult {
    for file in ["colors.c", "colors.cpp"] {
        let p = Project::new()?;
        let source = r#"#define OPTION(key,value) key = value
#define LIST(OP) \
 OP(RED, "hot,bright") \
 OP(BLUE, "cold")
enum Color {
  OPTION(WHITE, 10),
#define ENTRY(name,label) COLOR_ ## name,
  LIST(ENTRY)
#undef ENTRY
  LAST
};
enum Another {
#define ENTRY(name,label) SECOND_##name,
  LIST(ENTRY)
#undef ENTRY
  END
};
"#;
        p.write(file, source)?;
        let first = p.build(false)?;
        assert_eq!(first.coverage.partial_files, 0);
        let rows = p.query(Query::Symbols { file: file.into() })?;
        for (name, site) in [
            ("WHITE", "OPTION(WHITE, 10)"),
            ("COLOR_RED", "LIST(ENTRY)"),
            ("COLOR_BLUE", "LIST(ENTRY)"),
            ("SECOND_BLUE", "LIST(ENTRY)"),
        ] {
            let matches: Vec<_> = rows
                .rows
                .iter()
                .filter_map(|r| match r {
                    QueryRow::Symbol(s) if s.name == name && s.kind == "field" => {
                        Some(&source[s.definition.start_byte..s.definition.end_byte])
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(matches, [site], "{file}: {name}");
        }
        p.write(
            file,
            &source.replace("#define ENTRY(name,label) SECOND_##name,", ""),
        )?;
        let updated = p.build(false)?;
        let rows = p.query(Query::Symbols { file: file.into() })?;
        assert!(
            !rows
                .rows
                .iter()
                .any(|r| matches!(r,QueryRow::Symbol(s) if s.name.starts_with("SECOND_")))
        );
        assert_eq!(
            normalized_index(&updated)?,
            normalized_index(&p.build(true)?)?
        );
    }
    Ok(())
}

#[test]
fn conditional_macro_shapes_have_to_agree_on_argument_syntax() -> TestResult {
    let p = Project::new()?;
    p.write(
        "main.c",
        "#include \"rules.h\"\nvoid run(void) { check(1, ==, 2); }\n",
    )?;
    for (other, partial) in [("check(a,op,b) 0", 0), ("check untyped", 1)] {
        p.write(
            "rules.h",
            &format!(
                "#if FEATURE\n#define check(a,op,b) (a op b)\n#else\n#define {other}\n#endif\n"
            ),
        )?;
        let report = p.build(false)?;
        assert_eq!(report.coverage.partial_files, partial);
        assert_eq!(
            normalized_index(&report)?,
            normalized_index(&p.build(true)?)?
        );
    }
    Ok(())
}

#[test]
fn concatenated_macro_strings_and_empty_arguments_follow_the_visible_definitions() -> TestResult {
    for file in ["macros.c", "macros.cpp"] {
        let p = Project::new()?;
        let body = r#"void run(void) {
  const char *message = PART("a") "," PART("b");
  OPT(1,,3);
  OPT(1,2, /*empty*/);
}"#;
        let macros = "#define PART(s) s\n#define OPT(a,b,c) a\n";
        p.write(file, &format!("{macros}{body}\n"))?;
        assert_eq!(p.build(false)?.coverage.partial_files, 0);
        let rows = p.query(Query::Explain {
            selector: selector(file, "run"),
        })?;
        let links = relationships(&rows);
        for name in ["PART", "OPT"] {
            assert_eq!(
                links
                    .iter()
                    .filter(|r| r
                        .target
                        .as_ref()
                        .is_some_and(|s| s.kind == "macro" && s.name == name))
                    .count(),
                2,
                "{file} {name}"
            );
        }
        p.write(file, &format!("{macros}#undef OPT\n{body}\n"))?;
        let report = p.build(false)?;
        assert_eq!(report.coverage.partial_files, 1);
        assert_eq!(
            normalized_index(&report)?,
            normalized_index(&p.build(true)?)?
        );
    }
    Ok(())
}

#[test]
fn macro_decorated_class_keeps_visible_out_of_line_member_candidates() -> TestResult {
    let p = Project::new()?;
    p.write(
        "include/api/writer.hpp",
        "namespace doc { class API_PUBLIC Writer { public: Writer(); void open(); }; }\n",
    )?;
    let source = "namespace doc { Writer::Writer() { open(); } }\n";
    let include = "#include <api/writer.hpp>\n";
    for (code, visible) in [
        (format!("{include}{source}"), true),
        (format!("{source}{include}"), false),
    ] {
        p.write("writer.cpp", &code)?;
        let report = p.build(false)?;
        let rows = p.query(Query::Explain {
            selector: selector("writer.cpp", "doc::Writer::Writer"),
        })?;
        let calls: Vec<_> = relationships(&rows)
            .into_iter()
            .filter(|r| r.relation == "calls" && r.expression == "open")
            .collect();
        assert!(!calls.is_empty());
        assert_eq!(
            calls.iter().any(|r| r.resolution == "candidate"
                && r.target.as_ref().is_some_and(
                    |t| t.qualified_name == "doc::Writer::open" && t.definitions.is_empty()
                )),
            visible,
            "{calls:?}"
        );
        if !visible {
            assert!(calls.iter().all(|r| r.target.is_none()));
        }
        assert_eq!(
            normalized_index(&report)?,
            normalized_index(&p.build(true)?)?
        );
    }
    Ok(())
}

#[test]
fn local_package_macros_are_candidates_until_search_roots_collide() -> TestResult {
    let p = Project::new()?;
    let file = "app/start.cpp";
    p.write(
        file,
        "#include <tools/check.h>\nvoid start(){ compare(1, !=, 2); }\n",
    )?;
    let header = "#define compare(a,op,b) ((a) op (b))\n";
    p.write("app/tools/include/tools/check.h", header)?;
    for (collision, partial) in [(false, 0), (true, 1)] {
        if collision {
            p.write("app/include/tools/check.h", header)?;
        }
        let report = p.build(false)?;
        assert_eq!(report.coverage.partial_files, partial);
        let rows = p.query(Query::Explain {
            selector: selector(file, "start"),
        })?;
        let edges = relationships(&rows);
        assert_eq!(
            edges.iter().any(|r| r.resolution == "candidate"
                && r.target.as_ref().is_some_and(|s| s.name == "compare")),
            !collision,
            "{edges:?}"
        );
        assert_eq!(
            normalized_index(&report)?,
            normalized_index(&p.build(true)?)?
        );
    }
    Ok(())
}

#[test]
fn type_operands_do_not_turn_pointer_declarations_or_typeid_into_macro_calls() -> TestResult {
    let p = Project::new()?;
    p.write("c.c","typedef void* Handle;\nvoid setup(void){ Handle (*current)(void); Handle (*load)(int, Handle); }\n")?;
    p.write("c.cpp", "void setup(){auto info=typeid(int);}\n")?;
    let report = p.build(false)?;
    assert_eq!(report.coverage.partial_files, 0);
    for file in ["c.c", "c.cpp"] {
        let rows = p.query(Query::Explain {
            selector: selector(file, "setup"),
        })?;
        assert!(
            !relationships(&rows).iter().any(|r| r.relation == "calls"),
            "{file}"
        );
    }
    Ok(())
}

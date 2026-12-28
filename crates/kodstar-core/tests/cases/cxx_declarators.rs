// Purpose: C/C++ 간접 반환형의 함수 선언, 선언·정의 연결과 콜백 필드를 검증한다.
// Pattern: Integration Test.
// Usage: engine이 헤더 구문 분석과 선언 변경 후의 호출 대상을 확인한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/declarators.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/functions.rs.

use crate::support::*;
use kodstar_core::*;

#[test]
fn c_pointer_return_declarations_resolve_to_the_matching_definitions() -> TestResult {
    let p = Project::new()?;
    p.write(
        "alloc.h",
        r#"void *reserve(int size);
void **resize(void *ptr, int size);
void caller(void) { resize(reserve(4), 8); }
void* reserve(int count) { return 0; }
void** resize(void* old, int count) { return 0; }
"#,
    )?;
    p.build(false)?;
    let rows = p.query(Query::Explain {
        selector: selector("alloc.h", "caller"),
    })?;
    let calls: Vec<_> = relationships(&rows)
        .into_iter()
        .filter(|edge| edge.relation == "calls")
        .collect();
    assert_eq!(calls.len(), 2, "{calls:?}");
    for (name, result) in [("reserve", "void*"), ("resize", "void**")] {
        assert!(
            calls.iter().any(|edge| edge.resolution == "resolved"
                && edge.target.as_ref().is_some_and(|s| s.name == name
                    && s.signature.ends_with(result)
                    && s.definitions.len() == 2)),
            "{calls:?}"
        );
    }
    Ok(())
}

#[test]
fn cpp_indirect_returns_are_callables_but_function_pointer_fields_are_not() -> TestResult {
    let p = Project::new()?;
    p.write(
        "buffer.hpp",
        r#"struct Buffer {
    const int *data();
    int &first();
    int &&last();
    int (*callback)(int);
};
Buffer &expose(Buffer &value) { return value; }
"#,
    )?;
    p.build(false)?;
    let symbols = p.query(Query::Symbols {
        file: "buffer.hpp".into(),
    })?;
    for (name, kind, result) in [
        ("Buffer::data", "method", "const int*"),
        ("Buffer::first", "method", "int&"),
        ("Buffer::last", "method", "int&&"),
        ("Buffer::callback", "field", ""),
        ("expose", "function", "Buffer&"),
    ] {
        let found: Vec<_> = symbols
            .rows
            .iter()
            .filter_map(|row| match row {
                QueryRow::Symbol(s) if s.qualified_name == name => Some(s),
                _ => None,
            })
            .collect();
        assert_eq!(found.len(), 1, "{name}: {:?}", symbols.rows);
        assert_eq!(found[0].kind, kind);
        assert!(found[0].signature.ends_with(result), "{found:?}");
    }
    Ok(())
}

#[test]
fn changing_the_return_indirection_detaches_a_mismatched_definition() -> TestResult {
    let p = Project::new()?;
    p.write(
        "provider.hpp",
        "#include \"api.hpp\"\nint *fetch() { return nullptr; }\n",
    )?;
    for (result, merged) in [("int *", true), ("int", false), ("const int *", false)] {
        p.write("api.hpp", &format!("{result} fetch();\n"))?;
        let update = p.build(false)?;
        let symbols = p.query(Query::Symbols {
            file: "api.hpp".into(),
        })?;
        let declaration = symbols
            .rows
            .iter()
            .find_map(|row| match row {
                QueryRow::Symbol(s) if s.name == "fetch" => Some(s),
                _ => None,
            })
            .ok_or("missing fetch declaration")?;
        assert_eq!(
            declaration.definitions.len(),
            if merged { 2 } else { 0 },
            "{result}"
        );
        if !merged {
            assert_eq!(
                snapshot::normalized_index(&update)?,
                snapshot::normalized_index(&p.build(true)?)?
            );
        }
    }
    Ok(())
}

#[test]
fn c_tags_neither_hide_imported_functions_nor_become_callable_targets() -> TestResult {
    let p = Project::new()?;
    p.write(
        "events.h",
        "struct event { int code; };\nint event(int code);\nstruct missing;\n",
    )?;
    p.write(
        "client.h",
        r#"#include "events.h"
int dispatch(void) {
    struct event *record;
    return event(1);
}
int invoke(int (*event)(int)) { return event(2); }
int unavailable(void) { return missing(); }
"#,
    )?;
    p.build(false)?;
    let calls = p.query(Query::Explain {
        selector: selector("client.h", "dispatch"),
    })?;
    let targets: Vec<_> = relationships(&calls)
        .into_iter()
        .filter(|edge| edge.relation == "calls")
        .filter_map(|edge| edge.target.as_ref())
        .map(|s| (s.file.as_str(), s.name.as_str(), s.kind.as_str()))
        .collect();
    assert_eq!(
        targets,
        [("events.h", "event", "function")],
        "{:?}",
        calls.rows
    );
    for caller in ["invoke", "unavailable"] {
        let rows = p.query(Query::Explain {
            selector: selector("client.h", caller),
        })?;
        let calls = relationships(&rows);
        assert!(calls.iter().any(|e| e.relation == "calls"), "{calls:?}");
        assert!(
            !calls
                .iter()
                .any(|e| e.relation == "calls" && e.target.is_some()),
            "{caller}: {calls:?}"
        );
    }
    Ok(())
}

#[test]
fn c_tag_alias_keeps_its_type_reference_and_the_tags_original_owner() -> TestResult {
    let p = Project::new()?;
    p.write(
        "record.h",
        "typedef struct record { int value; } Record;\nint record(int value);\n",
    )?;
    p.write(
        "read.h",
        "#include \"record.h\"\nint read_value(Record *entry) { return record(1); }\n",
    )?;
    p.build(false)?;
    let rows = p.query(Query::Explain {
        selector: selector("record.h", "Record"),
    })?;
    let edges = relationships(&rows);
    assert!(
        edges.iter().any(|e| e.relation == "uses_type"
            && e.resolution == "resolved"
            && e.target
                .as_ref()
                .is_some_and(|s| s.qualified_name == "record" && s.kind == "struct")),
        "{edges:?}"
    );
    let rows = p.query(Query::Explain {
        selector: selector("read.h", "read_value"),
    })?;
    let edges = relationships(&rows);
    for (relation, name, kind) in [
        ("uses_type", "Record", "type"),
        ("calls", "record", "function"),
    ] {
        assert!(
            edges.iter().any(|edge| edge.relation == relation
                && edge.resolution == "resolved"
                && edge
                    .target
                    .as_ref()
                    .is_some_and(|s| s.name == name && s.kind == kind)),
            "{relation}: {edges:?}"
        );
    }
    Ok(())
}

#[test]
fn calling_convention_in_a_function_typedef_keeps_the_real_declaration() -> TestResult {
    let p = Project::new()?;
    p.write("hooks.h", "typedef ULONG PROVIDER_CALL _RUN_ACTION(PVOID Context, ULONG Type, PVOID Setting);\ntypedef _RUN_ACTION *Action;\nint process(void){return 0;}\n")?;
    let report = p.build(false)?;
    assert_eq!(
        (report.coverage.failed_files, report.coverage.partial_files),
        (0, 0)
    );
    let output = p.query(Query::Symbols {
        file: "hooks.h".into(),
    })?;
    assert!(
        output
            .rows
            .iter()
            .any(|r| matches!(r,QueryRow::Symbol(s) if s.name=="process"))
    );
    assert!(
        !output
            .rows
            .iter()
            .any(|r| matches!(r,QueryRow::Symbol(s) if s.name=="PROVIDER_CALL"))
    );
    assert!(
        output
            .rows
            .iter()
            .any(|r| matches!(r,QueryRow::Symbol(s) if s.name=="_RUN_ACTION" && s.kind=="type")),
        "{:?}",
        output.rows
    );
    p.write(
        "hooks.h",
        "typedef ULONG unexpected + RunAction(PVOID ctx);\n",
    )?;
    let broken = p.build(false)?;
    assert!(broken.coverage.failed_files + broken.coverage.partial_files > 0);
    Ok(())
}

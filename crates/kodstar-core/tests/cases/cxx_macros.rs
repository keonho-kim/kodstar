// Purpose: 전처리 정의의 위치·헤더 가시성과 불확실한 래퍼 처리 검증.
// Pattern: Integration Test.
// Usage: 엔진 통합 테스트가 직접 정의·조건부 정의를 조회하고 헤더 수정 결과를 대조한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/macros.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/macros/lookup.rs.

use crate::support::*;
use kodstar_core::*;

#[test]
fn direct_macro_calls_follow_declaration_order_and_undef() -> TestResult {
    let p = Project::new()?;
    p.write(
        "ops.h",
        "int before(void) { return SCALE(1); }\n\
         #define SCALE(x) ((x) * 2)\n\
         int during(void) { return SCALE(2); }\n\
         #undef SCALE\n\
         int after(void) { return SCALE(3); }\n",
    )?;
    p.build(false)?;
    for (caller, visible) in [("before", false), ("during", true), ("after", false)] {
        let rows = p.query(Query::Explain {
            selector: selector("ops.h", caller),
        })?;
        assert_eq!(
            relationships(&rows).iter().any(|e| {
                e.resolution == "resolved"
                    && e.target
                        .as_ref()
                        .is_some_and(|s| s.kind == "macro" && s.name == "SCALE")
            }),
            visible,
            "{:?}",
            rows.rows
        );
    }
    Ok(())
}

#[test]
fn header_macro_targets_follow_the_selected_include_across_updates() -> TestResult {
    let p = Project::new()?;
    p.write("unrelated.h", "#define NEXT(n) ((n)+2)\n")?;
    p.write(
        "client.h",
        "#include \"api.h\"\nint caller(void) { return NEXT(1); }\n",
    )?;
    for (body, expected) in [
        (
            "#ifndef API_H\n#define API_H\n#define NEXT(x) ((x)+1)\n#endif\n",
            Some("resolved"),
        ),
        (
            "#if CONFIG\n#define NEXT(x) ((x)+1)\n#endif\n",
            Some("candidate"),
        ),
        ("/* removed */\n", None),
    ] {
        p.write("api.h", body)?;
        p.build(false)?;
        let rows = p.query(Query::Explain {
            selector: selector("client.h", "caller"),
        })?;
        let edges = relationships(&rows);
        let targets: Vec<_> = edges
            .iter()
            .filter_map(|e| {
                let target = e.target.as_ref()?;
                (target.name == "NEXT").then_some((
                    target.file.as_str(),
                    target.kind.as_str(),
                    e.resolution.as_str(),
                ))
            })
            .collect();
        let wanted: Vec<_> = expected
            .map(|state| ("api.h", "macro", state))
            .into_iter()
            .collect();
        assert_eq!(targets, wanted, "{:?}", rows.rows);
    }
    Ok(())
}

#[test]
fn header_wrappers_use_the_declared_parameter_and_reject_token_pasting() -> TestResult {
    let p = Project::new()?;
    p.write(
        "factory.h",
        "#define MAKE(T,N) static inline T N(void) { return 1; }\n\
         MAKE(int,generated)\n\
         #define JOIN(N) int prefix_##N(void) { return 1; }\n\
         JOIN(unknown)\n\
         int caller(void) { return generated()+unknown(); }\n",
    )?;
    p.build(false)?;
    let rows = p.query(Query::Explain {
        selector: selector("factory.h", "caller"),
    })?;
    let edges = relationships(&rows);
    assert!(
        edges.iter().any(|e| e.resolution == "candidate"
            && e.target
                .as_ref()
                .is_some_and(|t| t.kind == "function" && t.name == "generated")),
        "{edges:?}"
    );
    assert!(
        !edges
            .iter()
            .any(|e| e.target.as_ref().is_some_and(|t| t.name == "unknown"))
    );
    Ok(())
}

#[test]
fn guarded_reinclusion_cannot_restore_an_undefined_macro_without_resetting_the_guard() -> TestResult
{
    let p = Project::new()?;
    p.write(
        "defs.h",
        "#ifndef DEFS_H\n#define DEFS_H\n#define SCALE(x) ((x)*2)\n#endif\n",
    )?;
    p.write(
        "client.h",
        r#"#include "defs.h"
#undef SCALE
#include "defs.h"
int absent(void) { return SCALE(1); }
#undef DEFS_H
#include "defs.h"
int restored(void) { return SCALE(2); }
"#,
    )?;
    p.build(false)?;
    for (caller, expected) in [("absent", false), ("restored", true)] {
        let rows = p.query(Query::Explain {
            selector: selector("client.h", caller),
        })?;
        let visible = relationships(&rows).iter().any(|edge| {
            edge.target
                .as_ref()
                .is_some_and(|s| s.name == "SCALE" && s.kind == "macro")
        });
        assert_eq!(visible, expected, "{caller}: {:?}", rows.rows);
    }
    p.write("defs.h", "#pragma once\n#define SCALE(x) ((x)*2)\n")?;
    let update = p.build(false)?;
    for caller in ["absent", "restored"] {
        let rows = p.query(Query::Explain {
            selector: selector("client.h", caller),
        })?;
        assert!(
            !relationships(&rows).iter().any(|edge| edge
                .target
                .as_ref()
                .is_some_and(|s| s.name == "SCALE" && s.kind == "macro")),
            "{caller}: {:?}",
            rows.rows
        );
    }
    assert_eq!(
        snapshot::normalized_index(&update)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn nested_header_undef_and_redefinition_retarget_incremental_calls_in_order() -> TestResult {
    let p = Project::new()?;
    p.write("defs.h", "#define SCALE(x) ((x)*2)\n")?;
    p.write("bridge.h", "#include \"change.h\"\n")?;
    p.write(
        "client.h",
        r#"#include "defs.h"
#include "bridge.h"
int caller(void) { return SCALE(1); }
"#,
    )?;
    for (change, expected) in [
        ("#undef SCALE\n", None),
        (
            "#ifdef CONFIG\n#undef SCALE\n#endif\n",
            Some(("defs.h", "candidate")),
        ),
        (
            "#undef SCALE\n#define SCALE(x) ((x)*3)\n",
            Some(("change.h", "resolved")),
        ),
    ] {
        p.write("change.h", change)?;
        let update = p.build(false)?;
        let rows = p.query(Query::Explain {
            selector: selector("client.h", "caller"),
        })?;
        let calls: Vec<_> = relationships(&rows)
            .into_iter()
            .filter_map(|edge| {
                let target = edge.target.as_ref()?;
                (target.name == "SCALE" && target.kind == "macro")
                    .then_some((target.file.as_str(), edge.resolution.as_str()))
            })
            .collect();
        assert_eq!(
            calls,
            expected.into_iter().collect::<Vec<_>>(),
            "{change}: {:?}",
            rows.rows
        );
        let current = snapshot::normalized_index(&update)?;
        assert_eq!(current, snapshot::normalized_index(&p.build(true)?)?);
    }
    Ok(())
}

#[test]
fn statement_macro_requirements_use_the_definition_visible_at_each_use() -> TestResult {
    let p = Project::new()?;
    p.write(
        "checks.h",
        "#define check(value) do {} while (0);\n#define finish() do {} while (0);\n",
    )?;
    let call = "void caller(void) {\n check(1)\n finish()\n}\n";
    let include = "#include \"checks.h\"\n";
    for (source, missing) in [
        (format!("{call}{include}"), true),
        (format!("{include}{call}"), false),
        (format!("{include}#undef check\n{call}"), true),
    ] {
        p.write("client.h", &source)?;
        let report = p.build(false)?;
        let db =
            rusqlite::Connection::open(std::path::Path::new(&report.cache).join("index.sqlite"))?;
        let incomplete: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM diagnostics WHERE code='source_macro_incomplete')",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(incomplete, missing, "{source}");
    }
    Ok(())
}

#[test]
fn a_nested_include_cycle_does_not_hide_the_following_macro_definition() -> TestResult {
    let p = Project::new()?;
    p.write("a.h", "#include \"b.h\"\n#define RELAY(x) ((x)+1)\n")?;
    p.write("b.h", "#if REENTER\n#include \"a.h\"\n#endif\n")?;
    p.write(
        "client.h",
        "#include \"a.h\"\nint run(void) { return RELAY(1); }\n",
    )?;
    p.build(false)?;
    let rows = p.query(Query::Explain {
        selector: selector("client.h", "run"),
    })?;
    assert!(
        relationships(&rows)
            .iter()
            .any(|e| e.resolution == "resolved"
                && e.target
                    .as_ref()
                    .is_some_and(|s| s.kind == "macro" && s.file == "a.h" && s.name == "RELAY")),
        "{:?}",
        rows.rows
    );
    Ok(())
}

#[test]
fn shared_conditional_paths_preserve_undef_and_later_definitions() -> TestResult {
    let p = Project::new()?;
    // Each branch reaches the same header. Resolving unrelated later events
    // must not require enumerating every combination of preprocessor choices.
    for i in 0..12 {
        let next = i + 1;
        p.write(
            &format!("step{i}.h"),
            &format!("#if A_{i}\n#include \"step{next}.h\"\n#endif\n#if B_{i}\n#include \"step{next}.h\"\n#endif\n"),
        )?;
    }
    p.write("step12.h", "#define SCALE(x) ((x)*2)\n")?;
    p.write("final.h", "#define SCALE(x) ((x)*3)\n")?;
    p.write(
        "client.h",
        r#"#include "step0.h"
#undef SCALE
int removed(void) { return SCALE(1); }
#include "step0.h"
int possible(void) { return SCALE(2); }
#undef SCALE
#include "final.h"
int last(void) { return SCALE(3); }
"#,
    )?;
    p.build(false)?;
    for (name, expected) in [
        ("removed", None),
        ("possible", Some(("step12.h", "candidate"))),
        ("last", Some(("final.h", "resolved"))),
    ] {
        let rows = p.query(Query::Explain {
            selector: selector("client.h", name),
        })?;
        let targets: Vec<_> = relationships(&rows)
            .into_iter()
            .filter_map(|edge| {
                let s = edge.target.as_ref()?;
                (s.kind == "macro" && s.name == "SCALE")
                    .then_some((s.file.as_str(), edge.resolution.as_str()))
            })
            .collect();
        assert_eq!(
            targets,
            expected.into_iter().collect::<Vec<_>>(),
            "{name}: {:?}",
            rows.rows
        );
    }
    Ok(())
}

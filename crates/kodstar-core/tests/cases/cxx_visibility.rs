// Purpose: C++ 헤더의 한정 이름 및 분리 메서드에서 포함 위치와 소유자를 검증한다.
// Pattern: Integration Test.
// Usage: engine 통합 테스트가 헤더 편집 전후의 실제 호출 대상을 확인한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/visibility.rs, crates/kodstar-core/tests/support/mod.rs.

use crate::support::*;
use kodstar_core::*;

fn calls(p: &Project, file: &str, name: &str) -> kodstar_core::Result<Collected> {
    p.query(Query::Explain {
        selector: selector(file, name),
    })
}

#[test]
fn relative_namespace_calls_choose_the_nearest_visible_namespace() -> TestResult {
    let p = Project::new()?;
    let api = "namespace svc { namespace cfg { namespace helpers { int load(); } } }\n";
    p.write("api.hpp", api)?;
    p.write("hidden.hpp", api)?;
    p.write("global.hpp", "namespace helpers { int load(); }\n")?;
    p.write("bridge.hpp", "#include \"api.hpp\"\n")?;
    let source = "namespace svc { namespace cfg { int run(){return helpers::load();} } }\n";
    p.write(
        "env.hpp",
        &format!("#include \"global.hpp\"\n#include \"bridge.hpp\"\n{source}"),
    )?;
    p.build(false)?;
    let result = calls(&p, "env.hpp", "svc::cfg::run")?;
    let edges = relationships(&result);
    assert!(
        edges.iter().any(|r| r.relation == "calls"
            && r.resolution == "resolved"
            && r.target.as_ref().is_some_and(
                |t| t.file == "api.hpp" && t.qualified_name == "svc::cfg::helpers::load"
            )),
        "{edges:?}"
    );
    assert!(!edges.iter().any(|r| {
        r.target
            .as_ref()
            .is_some_and(|t| t.file == "hidden.hpp" || t.file == "global.hpp")
    }));
    p.write("env.hpp", &format!("{source}#include \"bridge.hpp\"\n"))?;
    let update = p.build(false)?;
    let early = calls(&p, "env.hpp", "svc::cfg::run")?;
    assert!(
        !relationships(&early)
            .iter()
            .any(|r| r.relation == "calls" && r.target.is_some()),
        "{:?}",
        early.rows
    );
    assert_eq!(
        snapshot::normalized_index(&update)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn reopened_namespace_sees_included_members_but_not_unrelated_providers() -> TestResult {
    let p = Project::new()?;
    let declaration = "namespace io { int read(); }\n";
    p.write("api.hpp", declaration)?;
    p.write("other.hpp", declaration)?;
    p.write(
        "consumer.hpp",
        "#include \"api.hpp\"\nnamespace io { void unused(); }\nint open(){ return io::read(); }\n",
    )?;
    p.build(false)?;
    let result = calls(&p, "consumer.hpp", "open")?;
    let edges = relationships(&result);
    assert!(
        edges.iter().any(|r| r.relation == "calls"
            && r.resolution == "resolved"
            && r.target
                .as_ref()
                .is_some_and(|t| t.file == "api.hpp" && t.qualified_name == "io::read")),
        "{edges:?}"
    );
    assert!(
        !edges
            .iter()
            .any(|r| r.target.as_ref().is_some_and(|t| t.file == "other.hpp"))
    );
    Ok(())
}

#[test]
fn nested_conditional_or_inferred_namespaces_stay_candidates() -> TestResult {
    let p = Project::new()?;
    p.write(
        "include/cfg.hpp",
        "namespace cfg { namespace helpers { int load(); } }\n",
    )?;
    for include in [
        "#include <cfg.hpp>\n",
        "#if ENABLED\n#include \"include/cfg.hpp\"\n#endif\n",
    ] {
        p.write(
            "env.hpp",
            &format!("{include}namespace cfg {{ int run(){{return helpers::load();}} }}\n"),
        )?;
        p.build(false)?;
        let result = calls(&p, "env.hpp", "cfg::run")?;
        assert!(
            relationships(&result).iter().any(|r| r.relation == "calls"
                && r.resolution == "candidate"
                && r.target
                    .as_ref()
                    .is_some_and(|t| t.qualified_name == "cfg::helpers::load")),
            "{:?}",
            result.rows
        );
    }
    Ok(())
}

#[test]
fn proven_class_does_not_make_feature_gated_members_unconditional() -> TestResult {
    let p = Project::new()?;
    p.write(
        "writer.hpp",
        r#"#ifndef WRITER_HPP
#define WRITER_HPP
struct Writer {
#ifdef FEATURE
    void close();
#endif
    void flush();
    void stop();
};
#endif
"#,
    )?;
    p.write(
        "impl.hpp",
        r#"#include "writer.hpp"
inline void Writer::stop(){ close(); flush(); }
inline void external(Writer& value){ value.close(); value.flush(); }
"#,
    )?;
    p.build(false)?;
    for caller in ["Writer::stop", "external"] {
        let result = calls(&p, "impl.hpp", caller)?;
        let edges = relationships(&result);
        for (name, expected) in [("close", "candidate"), ("flush", "resolved")] {
            let edge = edges
                .iter()
                .find(|r| {
                    r.relation == "calls" && r.target.as_ref().is_some_and(|t| t.name == name)
                })
                .ok_or_else(|| format!("{caller} did not find {name}: {edges:?}"))?;
            assert_eq!(edge.resolution, expected, "{caller} -> {name}: {edges:?}");
        }
    }
    Ok(())
}

#[test]
fn inline_methods_use_only_the_proven_class_and_its_visible_members() -> TestResult {
    let p = Project::new()?;
    let declaration = "namespace io { struct Writer { void close(); void stop(); }; }\n";
    p.write(
        "writer.hpp",
        &format!("{declaration}#include \"writer-inl.hpp\"\n"),
    )?;
    p.write("unrelated.hpp", declaration)?;
    p.write(
        "writer-inl.hpp",
        "namespace io { inline void Writer::close(){} inline void Writer::stop(){close();} }\n",
    )?;
    p.build(false)?;
    let result = calls(&p, "writer-inl.hpp", "io::Writer::stop")?;
    let edges = relationships(&result);
    assert!(
        edges.iter().any(|r| r.relation == "calls"
            && r.resolution == "resolved"
            && r.target.as_ref().is_some_and(
                |t| t.qualified_name == "io::Writer::close" && t.definitions.len() == 2
            )),
        "{edges:?}"
    );
    assert!(
        !edges
            .iter()
            .any(|r| r.target.as_ref().is_some_and(|t| t.file == "unrelated.hpp"))
    );
    p.write(
        "writer.hpp",
        &format!("#include \"writer-inl.hpp\"\n{declaration}"),
    )?;
    let update = p.build(false)?;
    let late = calls(&p, "writer-inl.hpp", "io::Writer::stop")?;
    assert!(
        !relationships(&late)
            .iter()
            .any(|r| r.relation == "calls" && r.resolution == "resolved"),
        "{:?}",
        late.rows
    );
    assert_eq!(
        snapshot::normalized_index(&update)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn conditional_inline_pair_preserves_a_possible_call_without_merging_owners() -> TestResult {
    let p = Project::new()?;
    p.write(
        "include/io/registry.hpp",
        r#"namespace io { struct State { void clear(); void shutdown(); }; }
#ifdef HEADER_ONLY
#include "registry-inl.hpp"
#endif
"#,
    )?;
    p.write(
        "include/io/registry-inl.hpp",
        r#"#ifndef HEADER_ONLY
#include <io/registry.hpp>
#endif
namespace io { inline void State::clear(){} inline void State::shutdown(){clear();} }
"#,
    )?;
    p.build(false)?;
    let edges = calls(&p, "include/io/registry-inl.hpp", "io::State::shutdown")?;
    assert!(
        relationships(&edges).iter().any(|r| r.relation == "calls"
            && r.resolution == "candidate"
            && r.target.as_ref().is_some_and(
                |t| t.qualified_name == "io::State::clear" && t.definitions.is_empty()
            )),
        "{:?}",
        edges.rows
    );
    let symbols = p.query(Query::Symbols {
        file: "include/io/registry.hpp".into(),
    })?;
    assert!(
        symbols.rows.iter().any(
            |r| matches!(r, QueryRow::Symbol(s) if s.name=="clear" && s.definitions.is_empty())
        )
    );
    Ok(())
}

#[test]
fn inferred_transitive_include_can_supply_a_candidate_but_cannot_merge_it() -> TestResult {
    let p = Project::new()?;
    p.write("src/api.h", "int target(int n);")?;
    p.write("src/platform/local.h", "#include \"api.h\"\n")?;
    p.write(
        "src/platform/main.c",
        "#include \"local.h\"\nint run(void){return target(1);}",
    )?;
    p.build(false)?;
    let q = calls(&p, "src/platform/main.c", "run")?;
    assert!(
        relationships(&q).iter().any(|r| r.resolution == "candidate"
            && r.target.as_ref().is_some_and(|t| t.file == "src/api.h")),
        "{:?}",
        q.rows
    );
    p.write("src/platform/local.h", "")?;
    let changed = p.build(false)?;
    let gone = calls(&p, "src/platform/main.c", "run")?;
    assert!(!relationships(&gone).iter().any(|r| r.target.is_some()));
    assert_eq!(
        snapshot::normalized_index(&changed)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn detached_method_uses_only_visible_fields_and_keeps_template_targets_provisional() -> TestResult {
    let p = Project::new()?;
    p.write(
        "include/queue.hpp",
        "namespace ns {template<typename T> struct Queue {void pop(){}};}",
    )?;
    p.write(
        "include/worker.hpp",
        "#include <queue.hpp>\nnamespace ns {struct Worker { Queue<int> events; void run(); };}",
    )?;
    p.write("hidden.hpp", "namespace ns {struct Queue {void pop(){}};}")?;
    p.write(
        "worker-inl.hpp",
        "#if MODE\n#include <worker.hpp>\n#endif\nnamespace ns {void Worker::run(){events.pop();}}",
    )?;
    p.build(false)?;
    let q = calls(&p, "worker-inl.hpp", "ns::Worker::run")?;
    let targets = relationships(&q)
        .into_iter()
        .filter(|r| r.relation == "calls" && r.target.is_some())
        .collect::<Vec<_>>();
    assert_eq!(targets.len(), 1, "{:?}", q.rows);
    assert_eq!(targets[0].resolution, "candidate");
    assert_eq!(
        targets[0].target.as_ref().unwrap().file,
        "include/queue.hpp"
    );
    p.write(
        "include/worker.hpp",
        "namespace ns {struct Worker {void run();};}",
    )?;
    let update = p.build(false)?;
    let gone = calls(&p, "worker-inl.hpp", "ns::Worker::run")?;
    assert!(
        !relationships(&gone)
            .iter()
            .any(|r| r.relation == "calls" && r.target.is_some())
    );
    assert_eq!(
        snapshot::normalized_index(&update)?,
        snapshot::normalized_index(&p.build(true)?)?
    );
    Ok(())
}

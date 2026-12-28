// Purpose: 관계 해석 중 취소한 뒤 이전 세대 보존과 재시도 결과를 검증한다.
// Pattern: Integration Test.
// Usage: cargo test -p kodstar-core --test engine parallel_resolution.
// Related: crates/kodstar-core/tests/support/snapshot.rs, crates/kodstar-core/src/application/analysis/resolve/facts.rs.

use crate::support::{Project, TestResult, relationships, selector, snapshot::normalized_index};
use kodstar_core::{Cancellation, Engine, ErrorKind, InitOptions, Query};

#[test]
fn cancelled_resolution_preserves_the_previous_graph_and_retry_matches_one_worker() -> TestResult {
    let project = Project::new()?;
    project.write("main.rs", "fn original() {} fn caller() { original(); }")?;
    let previous = project.build(false)?;
    let published = normalized_index(&previous)?;

    // Include staged bases and external targets as well as ordinary calls.
    let calls = "target();\n".repeat(2100);
    project.write(
        "main.rs",
        &format!("fn target() {{}} fn caller() {{ {calls} }}"),
    )?;
    project.write(
        "widget.js",
        &format!("function target() {{}} function caller() {{ {calls} }}"),
    )?;

    project.write("inherit.ts", "import { send } from 'remote'; class Base { run() {} } class Child extends Base { work(){ this.run(); send(); } }")?;

    // Indirect declarations are shared. Macro visibility changes at #undef
    // within a file and must not leak into another reader or generation.
    project.write(
        "api.h",
        "#pragma once\nvoid run(void);\n#define TASK() run()\n",
    )?;
    project.write("adapter.h", "#include \"api.h\"\n")?;
    project.write(
        "worker.cpp",
        concat!(
            "#include \"adapter.h\"\nvoid first() { TASK(); TASK(); run(); }\n",
            "#undef TASK\nvoid second() { TASK(); run(); }\n",
        ),
    )?;
    project.write(
        "worker.c",
        "#include \"api.h\"\nvoid other(void) { TASK(); run(); }\n",
    )?;

    // Keep source paths identical for logical symbol identities without
    // replacing the generation that the cancelled update must preserve.
    let mut options = project.options();
    options.overrides.jobs = Some(1);
    let serial = Engine::new(project.directory.join("serial"))?.init(
        &options,
        InitOptions::default(),
        &Cancellation::default(),
        &mut |_| Ok(()),
    )?;
    assert_eq!(serial.workers, 1);
    assert!(serial.coverage.relationships >= 4200);

    options.overrides.jobs = Some(2);
    let full = InitOptions {
        full: true,
        ..InitOptions::default()
    };
    let cancel = Cancellation::default();
    let interrupted = project
        .engine
        .init(&options, full.clone(), &cancel, &mut |event| {
            if event.phase == "resolve"
                && event
                    .current_task
                    .as_ref()
                    .is_some_and(|path| !path.is_empty())
            {
                cancel.cancel();
            }
            Ok(())
        });
    assert!(cancel.is_cancelled());
    assert_eq!(
        interrupted.expect_err("cancelled update").kind,
        ErrorKind::Cancelled
    );
    assert_eq!(normalized_index(&previous)?, published);
    let saved = project.query(Query::Deps {
        selector: selector("main.rs", "caller"),
    })?;
    assert_eq!(
        saved.metadata.as_ref().ok_or("metadata")?.generation,
        Some(previous.generation)
    );
    let prior = relationships(&saved);
    assert_eq!(prior.len(), 1);
    assert_eq!(prior[0].target.as_ref().ok_or("callee")?.name, "original");

    let retry = project
        .engine
        .init(&options, full, &Cancellation::default(), &mut |_| Ok(()))?;
    assert_eq!(retry.workers, 2);
    assert_eq!(retry.generation, previous.generation + 1);
    assert_eq!(normalized_index(&retry)?, normalized_index(&serial)?);
    Ok(())
}

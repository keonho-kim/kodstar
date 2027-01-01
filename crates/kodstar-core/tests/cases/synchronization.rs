// Purpose: 일반 명령의 공통 증분 동기화와 초기 생성·실패·우회 계약 검증.
// Pattern: Integration Test.
// Usage: engine 통합 테스트의 하위 모듈로 실행.
// Related: crates/kodstar-core/tests/engine.rs, crates/kodstar-core/tests/support/mod.rs.

use crate::support::*;
use kodstar_core::*;

#[test]
fn all_secondary_commands_synchronize_before_running() -> TestResult {
    let project = Project::new()?;
    project.write("main.rs", "fn first() {}")?;
    let first = project.build(false)?;
    for (index, command) in [
        Command::Status {
            doctor: false,
            refresh: Refresh::Metadata,
        },
        Command::Status {
            doctor: true,
            refresh: Refresh::Metadata,
        },
        Command::Languages {
            refresh: Refresh::Metadata,
        },
        Command::Cache {
            request: CacheRequest::List,
            refresh: Refresh::Metadata,
        },
    ]
    .into_iter()
    .enumerate()
    {
        project.write("main.rs", &format!("fn version_{index}() {{}}"))?;
        let sink = project.run(command)?;
        let metadata = sink.metadata.ok_or("metadata")?;
        assert_eq!(
            metadata.generation,
            Some(first.generation + index as i64 + 1)
        );
        assert_eq!(metadata.freshness, "metadata_checked");
        assert_eq!(metadata.coverage.symbols, 2);
    }
    Ok(())
}

#[test]
fn partial_synchronization_keeps_diagnostics_recovery_and_cleanup_usable() -> TestResult {
    let project = Project::new()?;
    project.write("main.rs", "fn first() {}")?;
    let first = project.build(false)?;
    project.write("main.rs", "fn broken( {")?;
    let mut sink = Collected::default();
    let summary = project.engine.query(
        &project.options(),
        &Query::Symbols {
            file: "main.rs".into(),
        },
        &QueryOptions::default(),
        &Cancellation::default(),
        &mut sink,
    )?;
    assert!(!summary.complete);
    assert!(sink.rows.is_empty());
    let diagnostic = project.run(Command::Status {
        doctor: true,
        refresh: Refresh::None,
    })?;
    assert_eq!(
        diagnostic.metadata.as_ref().ok_or("metadata")?.generation,
        Some(first.generation + 1)
    );
    assert!(
        diagnostic
            .rows
            .iter()
            .any(|r| matches!(r, QueryRow::Diagnostic(d) if d.code == "source_syntax_partial"))
    );
    assert_eq!(
        diagnostic
            .metadata
            .ok_or("metadata")?
            .coverage
            .partial_files,
        1
    );
    project.write("main.rs", "fn first() {}")?;
    let recovered = project.run(Command::Status {
        doctor: false,
        refresh: Refresh::Metadata,
    })?;
    assert_eq!(
        recovered.metadata.ok_or("metadata")?.generation,
        Some(first.generation + 2)
    );
    assert!(recovered.summary.ok_or("summary")?.complete);
    project.write("main.rs", "fn broken( {")?;
    project.cleanup(CacheRequest::Clean { all: false })?;
    assert!(
        !std::path::Path::new(&first.cache)
            .join("index.sqlite")
            .exists()
    );
    Ok(())
}

#[test]
fn global_reports_do_not_create_an_initial_project_index() -> TestResult {
    let project = Project::new()?;
    project.write("main.rs", "fn broken( {")?;
    for command in [
        Command::Languages {
            refresh: Refresh::Metadata,
        },
        Command::Cache {
            request: CacheRequest::List,
            refresh: Refresh::Metadata,
        },
    ] {
        let sink = project.run(command)?;
        assert_eq!(sink.metadata.ok_or("metadata")?.generation, None);
    }
    let error = project
        .run(Command::Status {
            doctor: false,
            refresh: Refresh::Metadata,
        })
        .expect_err("build is required");
    assert_eq!(error.kind, ErrorKind::NotFound);
    Ok(())
}

#[test]
fn switching_refresh_modes_only_publishes_actual_edits() -> TestResult {
    let project = Project::new()?;
    let write = |name: &str| {
        project.write(
            "main.rs",
            &format!("fn target() {{}} fn {name}() {{ target(); }}"),
        )
    };
    write("first")?;
    let start = project.build(false)?.generation;
    let check = |refresh, generation, caller| -> TestResult {
        let result = project.run(Command::Query(Box::new(QueryRequest {
            query: Query::Refs {
                selector: selector("main.rs", "target"),
            },
            options: QueryOptions {
                refresh,
                ..QueryOptions::default()
            },
        })))?;
        assert_eq!(
            result.metadata.as_ref().ok_or("metadata")?.generation,
            Some(generation)
        );
        let links = relationships(&result);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].source.name, caller);
        Ok(())
    };
    check(Refresh::Metadata, start, "first")?;
    write("other")?;
    check(Refresh::None, start, "first")?;
    check(Refresh::Metadata, start + 1, "other")?;
    check(Refresh::Verify, start + 1, "other")?;
    write("third")?;
    check(Refresh::Verify, start + 2, "third")?;
    check(Refresh::None, start + 2, "third")?;
    Ok(())
}

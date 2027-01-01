// Purpose: 프로젝트 데이터 보호와 분석 캐시의 갱신·재생성 경계 검증.
// Pattern: Integration Test.
// Usage: engine 통합 테스트가 임시 프로젝트의 작업 파일과 캐시를 확인.
// Related: crates/kodstar-core/tests/support/mod.rs, crates/kodstar-core/src/application/analysis/discovery.rs.

use crate::support::*;
use kodstar_core::*;
use std::fs;

#[test]
fn indexing_excludes_its_own_storage_and_git_control_files() -> TestResult {
    let p = Project::new()?;
    p.write("main.rs", "fn local() {}")?;
    p.write(".git", "gitdir: ../missing-git-metadata\n")?;
    let report = p.build(false)?;
    assert_eq!(report.coverage.scanned_files, 1);
    assert!(p.root.join(".kodstar/index.sqlite").is_file());
    assert_eq!(fs::read_to_string(p.root.join("main.rs"))?, "fn local() {}");
    Ok(())
}

#[test]
fn saved_symbols_keep_their_package_until_a_manifest_change_is_refreshed() -> TestResult {
    let p = Project::new()?;
    p.write(
        "member/Cargo.toml",
        "[package]\nname='member'\nversion='0.1.0'\n",
    )?;
    p.write("member/src/lib.rs", "pub fn preserved() {}")?;
    p.build(false)?;
    let query = Query::Symbols {
        file: "member/src/lib.rs".into(),
    };
    let original = p.query(query.clone())?;
    assert!(!original.rows.is_empty());
    fs::remove_file(p.root.join("member/Cargo.toml"))?;
    let cached = p.query(query)?;
    assert_eq!(
        serde_json::to_value(&cached.rows)?,
        serde_json::to_value(&original.rows)?
    );
    assert!(!p.root.join("member/Cargo.toml").exists());
    Ok(())
}

#[test]
fn edits_after_parsing_are_visible_on_the_next_refresh() -> TestResult {
    let project = Project::new()?;
    project.write("main.rs", "fn captured() {}")?;
    let mut edited = false;
    let report = project.engine.init(
        &project.options(),
        InitOptions::default(),
        &Cancellation::default(),
        &mut |event| {
            if !edited && event.phase == "parse" && event.completed_files == 1 {
                fs::write(project.root.join("main.rs"), "fn edited_later() {}")
                    .map_err(|e| Error::caused_by("edit fixture", e))?;
                edited = true;
            }
            Ok(())
        },
    )?;
    assert!(edited);
    let result = project.query(Query::Symbols {
        file: "main.rs".into(),
    })?;
    assert!(
        result
            .rows
            .iter()
            .any(|row| matches!(row,QueryRow::Symbol(s) if s.name=="captured"))
    );
    let next = project.engine.init(
        &project.options(),
        InitOptions::default(),
        &Cancellation::default(),
        &mut |_| Ok(()),
    )?;
    assert_eq!(next.generation, report.generation + 1);
    let result = project.query(Query::Symbols {
        file: "main.rs".into(),
    })?;
    assert!(
        result
            .rows
            .iter()
            .any(|row| matches!(row,QueryRow::Symbol(s) if s.name=="edited_later"))
    );
    Ok(())
}

#[test]
fn cache_cleanup_preserves_project_data_and_refresh_recreates_analysis() -> TestResult {
    let project = Project::new()?;
    project.write("main.rs", "fn preserved() {}")?;
    project.write(".kodstar/user.rs", "fn private() {}")?;
    let report = project.build(false)?;
    assert_eq!(report.coverage.scanned_files, 1);
    let guarded = project.cleanup(CacheRequest::Clean { all: false })?;
    assert!(
        guarded
            .rows
            .iter()
            .any(|r| matches!(r,QueryRow::Cache(e) if e.reason==Some("unknown_data")))
    );
    assert_eq!(
        fs::read_to_string(project.root.join(".kodstar/user.rs"))?,
        "fn private() {}"
    );
    fs::remove_file(project.root.join(".kodstar/user.rs"))?;
    project.cleanup(CacheRequest::Clean { all: false })?;
    assert!(
        !std::path::Path::new(&report.cache)
            .join("index.sqlite")
            .exists()
    );
    let mut sink = Collected::default();
    project.engine.query(
        &project.options(),
        &Query::Symbols {
            file: "main.rs".into(),
        },
        &QueryOptions::default(),
        &Cancellation::default(),
        &mut sink,
    )?;
    assert!(
        sink.rows
            .iter()
            .any(|row| matches!(row,QueryRow::Symbol(s) if s.name=="preserved"))
    );
    Ok(())
}

#[test]
fn saved_queries_do_not_rewrite_inventory_or_analysis_databases() -> TestResult {
    let project = Project::new()?;
    project.write("main.rs", "fn stable() {}")?;
    let report = project.build(false)?;
    let path = std::path::Path::new(&report.cache).join("inventory.sqlite");
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1);
    let index = std::path::Path::new(&report.cache).join("index.sqlite");
    fs::OpenOptions::new()
        .write(true)
        .open(&index)?
        .set_modified(old)?;
    fs::OpenOptions::new()
        .write(true)
        .open(&path)?
        .set_modified(old)?;
    project.engine.query(
        &project.options(),
        &Query::Symbols {
            file: "main.rs".into(),
        },
        &QueryOptions {
            refresh: Refresh::None,
            ..QueryOptions::default()
        },
        &Cancellation::default(),
        &mut Collected::default(),
    )?;
    assert_eq!(fs::metadata(path)?.modified()?, old);
    assert_eq!(fs::metadata(index)?.modified()?, old);
    Ok(())
}

#[cfg(unix)]
#[test]
fn timestamp_only_edits_keep_the_same_analysis_without_changing_permissions() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let p = Project::new()?;
    p.write("main.rs", "fn main() {}")?;
    let path = p.root.join("main.rs");
    let initial = p.build(false)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640))?;
    fs::File::open(&path)?
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000))?;
    let next = p.build(false)?;
    assert_eq!(next.parsed_files, 0);
    assert_eq!(next.generation, initial.generation);
    assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o640);
    Ok(())
}

#[test]
fn saved_reads_observe_publication_and_recreation_at_the_same_cache_path() -> TestResult {
    let p = Project::new()?;
    let inspect = || {
        p.query(Query::Deps {
            selector: selector("main.rs", "caller"),
        })
    };
    for (i, target) in ["first", "second", "third"].into_iter().enumerate() {
        if i == 2 {
            p.cleanup(CacheRequest::Clean { all: false })?;
            assert!(inspect().is_err());
        }
        p.write(
            "main.rs",
            &format!("fn {target}() {{}} fn caller() {{ {target}() }}"),
        )?;
        let report = p.build(false)?;
        for _ in 0..2 {
            let read = inspect()?;
            let deps = relationships(&read);
            assert_eq!(deps.len(), 1);
            assert_eq!(deps[0].target.as_ref().ok_or("target")?.name, target);
            assert_eq!(
                read.metadata.as_ref().ok_or("metadata")?.generation,
                Some(report.generation)
            );
        }
        p.doctor()?;
    }
    Ok(())
}

#[test]
fn doctor_rejects_an_incomplete_reverse_index() -> TestResult {
    let p = Project::new()?;
    p.write("main.rs", "fn target() {} fn caller() { target(); }")?;
    let report = p.build(false)?;
    let c = rusqlite::Connection::open(std::path::Path::new(&report.cache).join("index.sqlite"))?;
    assert!(c.execute("DELETE FROM graph_edges", [])? > 0);
    drop(c);
    assert!(p.doctor().is_err());
    Ok(())
}

#[test]
fn saved_graph_queries_isolate_filters_candidates_and_traversal_state() -> TestResult {
    let p = Project::new()?;
    p.write("main.rs", "fn leaf() {} fn caller() { leaf(); missing(); }")?;
    p.build(false)?;
    let caller = || selector("main.rs", "caller");
    let public = || p.query(Query::Deps { selector: caller() });
    let first = public()?;
    assert_eq!(relationships(&first).len(), 1);
    let evidence = p.query(Query::Explain { selector: caller() })?;
    assert!(
        relationships(&evidence)
            .iter()
            .any(|edge| edge.resolution == "unresolved")
    );
    let filtered = p.run(Command::Query(Box::new(QueryRequest {
        query: Query::Deps { selector: caller() },
        options: QueryOptions {
            refresh: Refresh::None,
            evidence: kodstar_core::Evidence::All,
            include_external: true,
            relations: vec![RelationKind::Imports],
            ..QueryOptions::default()
        },
    })))?;
    assert!(relationships(&filtered).is_empty());
    let second = public()?;
    assert_eq!(
        serde_json::to_value(first.rows)?,
        serde_json::to_value(second.rows)?
    );
    Ok(())
}

#[test]
fn stored_explanation_verifies_only_its_document_after_cancelled_refresh() -> TestResult {
    let p = Project::new()?;
    p.write(
        "main.rs",
        "// ADR: docs/design.md#review\nfn decision() {}\n",
    )?;
    p.write("docs/design.md", "# Review\n")?;
    p.build(false)?;
    p.write("other.rs", "fn changed() {}")?;
    let cancel = Cancellation::default();
    let result = p.engine.init(
        &p.options(),
        InitOptions::default(),
        &cancel,
        &mut |event| {
            if event.phase == "parse" {
                cancel.cancel();
            }
            Ok(())
        },
    );
    assert_eq!(result.unwrap_err().kind, ErrorKind::Cancelled);
    let explain = || {
        p.query(Query::Explain {
            selector: selector("main.rs", "decision"),
        })
    };
    assert!(
        explain()?
            .rows
            .iter()
            .any(|row| { matches!(row, QueryRow::Documentation(doc) if doc.target.is_some()) })
    );
    p.write("docs/design.md", "# Edited\n")?;
    let stale = explain()?;
    assert!(stale.rows.iter().any(|row| {
        matches!(row, QueryRow::Documentation(doc) if doc.target.is_none()
            && doc.reason == Some("document_unavailable"))
    }));
    assert!(
        stale
            .rows
            .iter()
            .any(|row| matches!(row, QueryRow::Symbol(_)))
    );
    Ok(())
}

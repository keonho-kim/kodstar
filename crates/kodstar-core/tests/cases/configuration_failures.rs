// Purpose: 잘못된 설정의 격리·가까운 설정 경계·복구 후 증분 일치 검증.
// Pattern: Differential Regression Test.
// Usage: engine 통합 검사에서 원문 실행 없이 잘못된 설정을 교체.
// Related: crates/kodstar-core/src/application/analysis/configurations/input.rs, crates/kodstar-core/src/application/analysis/resolve/javascript/configurations.rs.

use crate::support::{snapshot::normalized_index, *};
use kodstar_core::*;

#[test]
fn invalid_nearest_configuration_blocks_ancestor_aliases_but_keeps_relative_imports() -> TestResult
{
    for invalid in [
        "{\"compilerOptions\":",
        "[]",
        r#"{"compilerOptions":{"paths":{"api":"wrong"}}}"#,
    ] {
        let p = Project::new()?;
        p.write(
            "tsconfig.json",
            r#"{"compilerOptions":{"paths":{"api":["./wrong.ts"]}}}"#,
        )?;
        p.write("wrong.ts", "export function target() {}")?;
        p.write("sub/right.ts", "export function target() {}")?;
        p.write("sub/tsconfig.json", invalid)?;
        p.write(
            "sub/caller.ts",
            "import { target } from 'api'; export function caller() { target(); }",
        )?;
        p.write(
            "sub/local.ts",
            "import { target } from './right'; export function local() { target(); }",
        )?;
        let failed = p.build(false)?;
        assert_eq!(failed.coverage.configuration_incomplete_files, 1);
        assert_eq!(failed.coverage.failed_files, 1);
        assert_eq!(unchanged(&p)?.generation, failed.generation);
        let rows = p.query(Query::Deps {
            selector: selector("sub/caller.ts", "caller"),
        })?;
        assert!(!rows.summary.as_ref().ok_or("summary")?.complete);
        assert!(relationships(&rows).iter().all(|r| r.target.is_none()));
        let rows = p.query(Query::Deps {
            selector: selector("sub/local.ts", "local"),
        })?;
        assert!(
            relationships(&rows)
                .iter()
                .any(|r| r.target.as_ref().is_some_and(|s| s.file == "sub/right.ts"))
        );
        assert_eq!(
            normalized_index(&failed)?,
            normalized_index(&p.build(true)?)?
        );
        p.write(
            "sub/tsconfig.json",
            r#"{"compilerOptions":{"paths":{"api":["./right.ts"]}}}"#,
        )?;
        let repaired = p.build(false)?;
        assert_eq!(repaired.coverage.failed_files, 0);
        assert_eq!(repaired.coverage.configuration_incomplete_files, 0);
        let rows = p.query(Query::Deps {
            selector: selector("sub/caller.ts", "caller"),
        })?;
        assert!(
            relationships(&rows)
                .iter()
                .any(|r| r.target.as_ref().is_some_and(|s| s.file == "sub/right.ts"))
        );
        assert_eq!(
            normalized_index(&repaired)?,
            normalized_index(&p.build(true)?)?
        );
    }
    Ok(())
}

#[test]
fn invalid_referenced_configuration_is_checked_before_any_facts_are_persisted() -> TestResult {
    let p = Project::new()?;
    p.write("tsconfig.json", r#"{"extends":"./settings/base.json"}"#)?;
    p.write(
        "settings/base.json",
        r#"{"compilerOptions":{"baseUrl":"..","paths":{"api":"invalid"}}}"#,
    )?;
    p.write("api.ts", "export function target() {}")?;
    p.write(
        "caller.ts",
        "import { target } from 'api'; export function caller() { target(); }",
    )?;
    let failed = p.build(false)?;
    assert_eq!(failed.coverage.failed_files, 1);
    assert_eq!(failed.coverage.configuration_incomplete_files, 1);
    assert_eq!(unchanged(&p)?.generation, failed.generation);
    let rows = p.query(Query::Deps {
        selector: selector("caller.ts", "caller"),
    })?;
    assert!(relationships(&rows).iter().all(|r| r.target.is_none()));
    assert_eq!(
        normalized_index(&failed)?,
        normalized_index(&p.build(true)?)?
    );
    p.write(
        "settings/base.json",
        r#"{"compilerOptions":{"paths":{"api":["../api.ts"]}}}"#,
    )?;
    let repaired = p.build(false)?;
    assert_eq!(repaired.coverage.configuration_incomplete_files, 0);
    let rows = p.query(Query::Deps {
        selector: selector("caller.ts", "caller"),
    })?;
    assert!(
        relationships(&rows)
            .iter()
            .any(|r| r.target.as_ref().is_some_and(|s| s.file == "api.ts"))
    );
    assert_eq!(
        normalized_index(&repaired)?,
        normalized_index(&p.build(true)?)?
    );
    Ok(())
}

fn unchanged(p: &Project) -> Result<InitReport> {
    p.engine.init(
        &p.options(),
        InitOptions {
            full: false,
            verify: false,
            path: None,
        },
        &Cancellation::default(),
        &mut |_| Ok(()),
    )
}

#[test]
fn removing_an_invalid_reference_retires_only_its_owned_analysis_state() -> TestResult {
    let p = Project::new()?;
    p.write("tsconfig.json", r#"{"extends":"./settings/base.json"}"#)?;
    p.write("settings/base.json", "{ broken configuration")?;
    p.write("api.ts", "export function target() {}")?;
    assert_eq!(p.build(false)?.coverage.failed_files, 1);
    p.write("tsconfig.json", "{}")?;
    let removed = p.build(false)?;
    assert_eq!(removed.coverage.failed_files, 0);
    assert_eq!(removed.coverage.configuration_incomplete_files, 0);
    assert!(p.root.join("settings/base.json").is_file());
    assert_eq!(
        normalized_index(&removed)?,
        normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn oversized_referenced_configuration_preserves_a_usable_graph() -> TestResult {
    let p = Project::new()?;
    p.write("tsconfig.json", r#"{"extends":"./settings/base.json"}"#)?;
    p.write(
        "settings/base.json",
        &format!(r#"{{"ignored":"{}"}}"#, "x".repeat(2048)),
    )?;
    p.write("api.ts", "export function target() {}")?;
    let config = p.directory.join("settings.toml");
    std::fs::write(&config, "max_file_bytes = 1024\n")?;
    let mut options = p.options();
    options.config = Some(config);
    let report = p.engine.init(
        &options,
        InitOptions {
            full: false,
            verify: false,
            path: None,
        },
        &Cancellation::default(),
        &mut |_| Ok(()),
    )?;
    assert_eq!(report.coverage.failed_files, 1);
    assert_eq!(report.coverage.configuration_incomplete_files, 1);
    let mut rows = Collected::default();
    p.engine.query(
        &options,
        &Query::Symbols {
            file: "api.ts".into(),
        },
        &QueryOptions {
            refresh: Refresh::None,
            ..QueryOptions::default()
        },
        &Cancellation::default(),
        &mut rows,
    )?;
    assert!(
        rows.rows
            .iter()
            .any(|r| matches!(r, QueryRow::Symbol(s) if s.name == "target"))
    );
    Ok(())
}

#[test]
fn workspace_config_inherits_paths_only_through_a_unique_member() -> TestResult {
    let p = Project::new()?;
    p.write("pnpm-workspace.yaml", "packages:\n  - 'packages/*'\n")?;
    p.write(
        "packages/config/package.json",
        r#"{"name":"@local/options"}"#,
    )?;
    p.write(
        "packages/config/base.json",
        r#"{"compilerOptions":{"paths":{"api":["./api.ts"]}}}"#,
    )?;
    p.write("packages/config/api.ts", "export function target() {}")?;
    p.write(
        "packages/app/package.json",
        r#"{"name":"app","devDependencies":{"@local/options":"workspace:*"}}"#,
    )?;
    p.write(
        "packages/app/tsconfig.json",
        r#"{"extends":"@local/options/base.json"}"#,
    )?;
    p.write(
        "packages/app/caller.ts",
        "import {target} from 'api'; export function caller(){ target() }",
    )?;
    let report = p.build(false)?;
    assert_eq!(report.coverage.configuration_incomplete_files, 0);
    let rows = p.query(Query::Deps {
        selector: selector("packages/app/caller.ts", "caller"),
    })?;
    assert!(
        relationships(&rows).iter().any(|r| r
            .target
            .as_ref()
            .is_some_and(|t| t.file == "packages/config/api.ts")),
        "{:?}",
        rows.rows
    );
    p.write(
        "packages/duplicate/package.json",
        r#"{"name":"@local/options"}"#,
    )?;
    assert_eq!(p.build(false)?.coverage.configuration_incomplete_files, 1);
    Ok(())
}

#[test]
fn linked_configuration_requires_an_indexed_entry_inside_its_package() -> TestResult {
    let p = Project::new()?;
    p.write(
        "app/package.json",
        r#"{"devDependencies":{"@org/options":"file:../config"}}"#,
    )?;
    p.write("app/tsconfig.json", r#"{"extends":"@org/options"}"#)?;
    p.write(
        "config/package.json",
        r#"{"name":"@org/options","tsconfig":"./base.json"}"#,
    )?;
    p.write("config/base.json", r#"{"compilerOptions":{"strict":true}}"#)?;
    assert_eq!(p.build(false)?.coverage.configuration_incomplete_files, 0);
    p.write(
        "config/package.json",
        r#"{"name":"@org/options","tsconfig":"../app/tsconfig.json"}"#,
    )?;
    assert_eq!(p.build(false)?.coverage.configuration_incomplete_files, 1);
    Ok(())
}

#[test]
fn missing_base_preserves_explicit_child_paths_and_reports_every_package() -> TestResult {
    let p = Project::new()?;
    p.write("tsconfig.json",r#"{"extends":["@unknown/first","@unknown/second"],"compilerOptions":{"baseUrl":".","paths":{"@local":["./right.ts"]}}}"#)?;
    p.write("right.ts", "export function run(){}")?;
    p.write(
        "main.ts",
        r#"import {run} from "@local"; export function caller(){run()}"#,
    )?;
    let first = p.build(false)?;
    assert_eq!(first.coverage.configuration_incomplete_files, 1);
    let rows = p.query(Query::Deps {
        selector: selector("main.ts", "caller"),
    })?;
    assert!(
        relationships(&rows)
            .iter()
            .any(|r| r.target.as_ref().is_some_and(|t| t.file == "right.ts")),
        "{:?}",
        rows.rows
    );
    let notes = p.doctor()?;
    assert_eq!(
        notes
            .rows
            .iter()
            .filter(|r| matches!(r,QueryRow::Diagnostic(d) if d.code=="external_configuration"))
            .count(),
        2
    );
    p.write(
        "tsconfig.json",
        r#"{"extends":"@unknown/first","compilerOptions":{"paths":{"@local":["./right.ts"]}}}"#,
    )?;
    let update = p.build(false)?;
    let rows = p.query(Query::Deps {
        selector: selector("main.ts", "caller"),
    })?;
    assert!(relationships(&rows).is_empty());
    assert_eq!(
        normalized_index(&update)?,
        normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn external_base_and_generated_alias_have_distinct_evidence() -> TestResult {
    let p = Project::new()?;
    p.write(
        "package.json",
        r#"{"name":"app","devDependencies":{"nuxt":"4","@acme/base":"1"}}"#,
    )?;
    p.write("nuxt.config.ts", "export default defineNuxtConfig({})")?;
    p.write(
        "tsconfig.json",
        r#"{"extends":["@acme/base","./.nuxt/tsconfig.json"]}"#,
    )?;
    p.write(
        "server/api.ts",
        "const app=create(); export const run=app.run; const hidden=app.hidden;",
    )?;
    p.write(
        "caller.ts",
        r#"import {run} from "~/server/api"; export function invoke(){run()}"#,
    )?;
    let result = p.build(false)?;
    assert_eq!(result.coverage.configuration_incomplete_files, 1);
    let exports = p.query(Query::Symbols {
        file: "server/api.ts".into(),
    })?;
    assert!(
        exports
            .rows
            .iter()
            .any(|r| matches!(r,QueryRow::Symbol(s) if s.name=="run" && s.kind=="field"))
    );
    assert!(
        !exports
            .rows
            .iter()
            .any(|r| matches!(r,QueryRow::Symbol(s) if s.name=="hidden"))
    );
    let why = p.query(Query::Explain {
        selector: selector("caller.ts", "invoke"),
    })?;
    assert!(
        relationships(&why)
            .iter()
            .any(|r| r.resolution == "candidate"
                && r.target.as_ref().is_some_and(|t| t.file == "server/api.ts")),
        "{:?}",
        why.rows
    );
    p.write("tsconfig.json", r#"{"extends":"@acme/base"}"#)?;
    let changed = p.build(false)?;
    let why = p.query(Query::Explain {
        selector: selector("caller.ts", "invoke"),
    })?;
    assert!(
        !relationships(&why)
            .iter()
            .any(|r| r.target.as_ref().is_some_and(|t| t.file == "server/api.ts"))
    );
    assert_eq!(
        normalized_index(&changed)?,
        normalized_index(&p.build(true)?)?
    );
    Ok(())
}

#[test]
fn only_the_selected_configuration_chain_affects_completeness() -> TestResult {
    let p = Project::new()?;
    p.write("tsconfig.json", r#"{"extends":"./base.json"}"#)?;
    p.write("base.json", r#"{"extends":"@missing/settings"}"#)?;
    p.write("caller.ts", "export function demo(){}")?;
    p.write("independent/tsconfig.json", "{}")?;
    p.write("independent/clean.ts", "export function local(){}")?;
    p.write("clean.rs", "fn local(){}")?;
    p.build(false)?;
    for (file, ok) in [
        ("caller.ts", false),
        ("independent/clean.ts", true),
        ("clean.rs", true),
    ] {
        let r = p.query(Query::Symbols { file: file.into() })?;
        let summary = r.summary.ok_or("summary")?;
        assert_eq!(summary.complete, ok, "{file} {:?}", summary.reasons);
        assert_eq!(summary.reasons.contains(&"configuration_incomplete"), !ok);
    }
    p.write("base.json", "{}")?;
    p.build(false)?;
    assert!(
        p.query(Query::Symbols {
            file: "caller.ts".into()
        })?
        .summary
        .unwrap()
        .complete
    );
    Ok(())
}

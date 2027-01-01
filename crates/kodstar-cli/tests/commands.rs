// Purpose: 실제 CLI의 분석·조회·출력·실패 계약 검증.
// Pattern: Integration Test.
// Usage: cargo test -p kodstar-cli --test commands.
// Related: crates/kodstar-cli/src/run.rs, crates/kodstar-cli/tests/support/mod.rs.

mod support;
use serde_json::Value;
use support::*;

#[test]
fn partial_lookup_replacement_and_deletion_release_database_handles() -> TestResult {
    fn check_wal(directory: &std::path::Path) -> std::io::Result<()> {
        for entry in std::fs::read_dir(directory)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                check_wal(&entry.path())?;
            } else if entry.file_name().to_string_lossy().ends_with("-wal") {
                assert_eq!(
                    entry.metadata()?.len(),
                    0,
                    "unclosed writer: {}",
                    entry.path().display()
                );
            }
        }
        Ok(())
    }
    let project = Project::new()?;
    std::fs::write(
        project.root.join("go.mod"),
        "module example.test/fixture\n\ngo 1.24\n",
    )?;
    std::fs::write(
        project.root.join("target.go"),
        "package fixture\nfunc Target() {}\n",
    )?;
    std::fs::write(
        project.root.join("caller.go"),
        "package fixture\nfunc Caller() { Target() }\n",
    )?;
    assert!(project.run(&["init", "--jobs", "1"])?.status.success());
    for definition in [
        "package fixture\nfunc Target() {}\nfunc Added() {}\n",
        "package fixture\n",
    ] {
        std::fs::write(project.root.join("target.go"), definition)?;
        let output = project.run(&[
            "search",
            "inspect",
            "caller.go",
            "--all",
            "--jobs",
            "1",
            "--format",
            "json",
        ])?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        check_wal(&project.root.join(".kodstar"))?;
        assert!(project.root.join(".kodstar/index.sqlite").is_file());
    }
    Ok(())
}

#[test]
fn initialization_and_queries_stream_structured_results_and_refresh() -> TestResult {
    let project = Project::new()?;
    project.write("fn target() {}\nfn caller() { target(); }\n")?;
    let build = project.run(&["init", "--format", "json"])?;
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let built: Value = serde_json::from_slice(&build.stdout)?;
    assert_eq!(built["schema_version"], 5);
    assert_eq!(built["complete"], true);
    assert_eq!(built["generation"], 1);
    let deps = project.run(&[
        "search",
        "inspect",
        "--direction",
        "out",
        "main.rs",
        "caller",
        "--format",
        "jsonl",
    ])?;
    assert!(
        deps.status.success(),
        "{}",
        String::from_utf8_lossy(&deps.stderr)
    );
    let events: Vec<Value> = String::from_utf8(deps.stdout)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    assert_eq!(events[0]["type"], "metadata");
    assert_eq!(events[0]["freshness"], "metadata_checked");
    assert!(
        events
            .iter()
            .any(|row| row["target"]["name"] == "target" && row["direction"] == "out")
    );
    assert_eq!(events.last().ok_or("missing summary")?["complete"], true);
    project.write("fn renamed() {}\nfn caller() { renamed(); }\n")?;
    let refreshed = project.run(&[
        "search",
        "inspect",
        "--direction",
        "out",
        "main.rs",
        "caller",
        "--verify",
        "--format",
        "json",
    ])?;
    assert!(refreshed.status.success());
    let updated: Value = serde_json::from_slice(&refreshed.stdout)?;
    assert_eq!(updated["generation"], 2);
    assert_eq!(updated["freshness"], "content_verified");
    assert_eq!(updated["results"][0]["target"]["name"], "renamed");
    Ok(())
}

#[test]
fn output_limit_returns_complete_json_with_a_truncation_exit_code() -> TestResult {
    let project = Project::new()?;
    project.write("fn one() {} fn two() {}")?;
    assert!(project.run(&["init"])?.status.success());
    let output = project.run(&[
        "search", "inspect", "main.rs", "--limit", "1", "--format", "json",
    ])?;
    assert_eq!(output.status.code(), Some(3));
    let value: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(value["complete"], false);
    assert_eq!(value["truncated"], true);
    assert_eq!(
        value["results"].as_array().ok_or("missing results")?.len(),
        1
    );
    Ok(())
}

#[test]
fn meaningful_options_and_values_are_rejected_before_analysis() -> TestResult {
    let project = Project::new()?;
    for args in [
        vec!["search", "inspect", "main.rs", "--no-refresh", "--verify"],
        vec![
            "search",
            "inspect",
            "--direction",
            "out",
            "main.rs",
            "f",
            "--direction",
            "in",
        ],
        vec![
            "search",
            "inspect",
            "--direction",
            "in",
            "main.rs",
            "f",
            "--direction",
            "out",
        ],
        vec![
            "search",
            "inspect",
            "main.rs",
            "f",
            "--depth",
            "2",
            "--transitive",
        ],
        vec!["search", "inspect", "main.rs", "f", "--relation", "unknown"],
        vec!["init", "--memory-budget", "12garbage"],
        vec!["init", "--jobs", "0"],
        vec!["init", "--sites"],
    ] {
        let output = project.run(&args)?;
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.is_empty());
    }
    assert!(!project.home.join(".kodstar").exists());
    Ok(())
}

#[test]
fn missing_index_reports_initialization_guidance_without_creating_cache() -> TestResult {
    let project = Project::new()?;
    let output = project.run(&["search", "inspect", "main.rs"])?;
    assert_eq!(output.status.code(), Some(4));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8(output.stderr)?.contains("init"));
    assert!(!project.home.join(".kodstar").exists());
    Ok(())
}

#[test]
fn text_status_and_languages_have_real_results() -> TestResult {
    let project = Project::new()?;
    project.write("fn target() {} fn caller() { target(); }")?;
    assert!(project.run(&["init"])?.status.success());
    let text = project.run(&[
        "search",
        "inspect",
        "--direction",
        "out",
        "main.rs",
        "caller",
        "--format",
        "text",
    ])?;
    assert!(text.status.success());
    assert!(String::from_utf8(text.stdout)?.contains("target"));
    let status = project.run(&["manage", "doctor", "--format", "json"])?;
    assert!(status.status.success());
    let status: Value = serde_json::from_slice(&status.stdout)?;
    assert_eq!(status["results"][0]["integrity"], "ok");
    let languages = project.run(&["manage", "languages", "--format", "json"])?;
    assert!(languages.status.success());
    let languages: Value = serde_json::from_slice(&languages.stdout)?;
    assert_eq!(
        languages["results"]
            .as_array()
            .ok_or("missing languages")?
            .len(),
        kodstar_core::Language::ALL.len()
    );
    Ok(())
}

#[test]
fn cache_commands_stream_candidates_and_do_not_delete_sources() -> TestResult {
    let project = Project::new()?;
    project.write("fn target() {}")?;
    assert!(project.run(&["init"])?.status.success());
    let list = project.run(&["manage", "cache-list", "--format", "json"])?;
    assert!(list.status.success());
    let list: Value = serde_json::from_slice(&list.stdout)?;
    assert_eq!(list["results"].as_array().ok_or("missing caches")?.len(), 1);
    let clean = project.run(&["manage", "cache-clean", "--format", "json"])?;
    assert!(clean.status.success());
    let clean: Value = serde_json::from_slice(&clean.stdout)?;
    assert_eq!(clean["results"][0]["action"], "removed");
    assert!(project.root.join("main.rs").exists());
    assert!(!project.root.join(".kodstar/index.sqlite").exists());
    assert!(project.root.join(".kodstar/project.json").is_file());
    assert!(
        project
            .run(&["search", "inspect", "main.rs"])?
            .status
            .success()
    );
    assert!(project.root.join(".kodstar/index.sqlite").is_file());
    Ok(())
}

#[test]
fn positional_initialization_root_must_agree_with_explicit_root() -> TestResult {
    let project = Project::new()?;
    project.write("fn target() {}")?;
    let good = project.run(&["init", ".", "--root", ".", "--format", "json"])?;
    assert!(good.status.success());
    let bad = project.run(&["init", ".", "--root", ".."])?;
    assert_eq!(bad.status.code(), Some(2));
    assert!(bad.stdout.is_empty());
    Ok(())
}

#[test]
fn default_inspection_and_explicit_evidence_work_across_cli_queries() -> TestResult {
    let p = Project::new()?;
    std::fs::write(p.root.join("api.h"), "#define SEND(x) sink((x))\n")?;
    std::fs::write(
        p.root.join("app.c"),
        "#include \"api.h\"\nint sink(int n){return n;}\nint invoke(void){return SEND(1);}\n",
    )?;
    assert!(p.run(&["init"])?.status.success());
    for (args, expected) in [
        (&["search", "inspect", "app.c"][..], 2usize),
        (&["search", "inspect", "app.c", "sink"], 1),
        (
            &[
                "search",
                "inspect",
                "app.c",
                "sink",
                "--direction",
                "in",
                "--evidence",
                "strict",
            ],
            0,
        ),
        (
            &[
                "search",
                "inspect",
                "--direction",
                "in",
                "app.c",
                "sink",
                "--evidence",
                "all",
            ],
            1,
        ),
    ] {
        let mut argv = args.to_vec();
        argv.extend(["--format", "json"]);
        let output = p.run(&argv)?;
        assert!(
            output.status.success(),
            "{:?}",
            String::from_utf8_lossy(&output.stderr)
        );
        let data: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(data["result_count"], expected);
        if expected == 1 {
            assert_eq!(data["results"][0]["resolution"], "inferred")
        }
    }
    Ok(())
}

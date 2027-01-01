// Purpose: CLI 메타데이터 명령의 동기화·명시적 cached 읽기·복구 예외 검증.
// Pattern: Integration Test.
// Usage: cargo test -p kodstar-cli --test synchronization.
// Related: crates/kodstar-cli/tests/support/mod.rs, crates/kodstar-cli/src/run.rs.

mod support;
use serde_json::Value;
use support::*;

#[test]
fn metadata_commands_share_synchronization_and_keep_explicit_recovery_paths() -> TestResult {
    let project = Project::new()?;
    project.write("fn first() {}")?;
    assert!(project.run(&["init"])?.status.success());
    for (index, args) in [
        vec!["search", "status"],
        vec!["manage", "doctor"],
        vec!["manage", "languages"],
        vec!["manage", "cache-list"],
    ]
    .into_iter()
    .enumerate()
    {
        project.write(&format!("fn version_{index}() {{}}"))?;
        let mut args = args;
        args.extend(["--format", "json"]);
        let result = project.run(&args)?;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let data: Value = serde_json::from_slice(&result.stdout)?;
        assert_eq!(data["generation"], index + 2);
        assert_eq!(data["freshness"], "metadata_checked");
    }
    project.write("fn broken( {")?;
    for args in [
        vec!["search", "status"],
        vec!["manage", "doctor"],
        vec!["manage", "languages"],
        vec!["manage", "cache-list"],
    ] {
        let result = project.run(&args)?;
        assert_eq!(
            result.status.code(),
            Some(if matches!(args[1], "status" | "doctor") {
                3
            } else {
                0
            })
        );
        if matches!(args[1], "status" | "doctor") {
            let data: Value = serde_json::from_slice(&result.stdout)?;
            assert_eq!(data["coverage"]["partial_files"], 1);
            assert_eq!(data["complete"], false);
            assert!(
                data["reasons"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|reason| reason == "source_syntax_partial")
            );
        }
        let mut args = args;
        args.extend(["--no-refresh", "--format", "json"]);
        let result = project.run(&args)?;
        assert!(
            result.status.code()
                == Some(if matches!(args[1], "status" | "doctor") {
                    3
                } else {
                    0
                }),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let data: Value = serde_json::from_slice(&result.stdout)?;
        assert_eq!(data["freshness"], "not_checked");
    }
    assert!(project.run(&["--help"])?.status.success());
    assert!(project.run(&["--version"])?.status.success());
    assert!(project.run(&["manage", "cache-clean"])?.status.success());
    Ok(())
}

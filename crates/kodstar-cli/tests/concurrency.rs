// Purpose: 동시 초기화·병렬 분석의 자원 부족과 배타 잠금 중 저장 조회를 검증.
// Pattern: Integration Test.
// Usage: cargo test -p kodstar-cli --test concurrency.
// Related: crates/kodstar-cli/tests/support/mod.rs, crates/kodstar-core/src/infrastructure/cache/mod.rs.

mod support;
use serde_json::Value;
use std::{fs::File, sync::Barrier, thread};
use support::{Project, TestResult};

#[test]
fn unavailable_worker_storage_preserves_the_complete_graph() -> TestResult {
    let project = Project::new()?;
    project.write("fn target() {} fn caller() { target(); }")?;
    let body = "    run()\n".repeat(4200);
    std::fs::write(
        project.root.join("worker.py"),
        format!("def run(): pass\ndef caller():\n{body}"),
    )?;
    let serial = project.run(&["init", "--jobs", "1", "--format", "json"])?;
    assert!(serial.status.success());
    let expected: Value = serde_json::from_slice(&serial.stdout)?;
    let output = project
        .command()
        .env("TMPDIR", project.home.join("missing"))
        .env("SQLITE_TMPDIR", &project.home)
        .args(["init", "--yes", "--full", "--jobs", "4", "--format", "json"])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let actual: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(actual["complete"], true);
    assert_eq!(actual["generation"], 2);
    assert_eq!(actual["coverage"], expected["coverage"]);
    assert!(
        project
            .run(&["manage", "doctor", "--no-refresh"])?
            .status
            .success()
    );
    Ok(())
}

#[test]
fn concurrent_initialization_publishes_one_generation() -> TestResult {
    let project = Project::new()?;
    project.write("fn caller() {}")?;
    let barrier = Barrier::new(8);
    let reports = thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    project.run(&["init", "--format", "json"])
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().expect("init worker"))
            .collect::<std::io::Result<Vec<_>>>()
    })?;
    let mut publications = 0;
    for output in reports {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(result["generation"], 1);
        publications += usize::from(result["results"][0]["changed"] == true);
    }
    assert_eq!(publications, 1);
    let saved = project.run(&[
        "search",
        "find",
        "caller",
        "--no-refresh",
        "--format",
        "json",
    ])?;
    assert!(saved.status.success());
    let rows: Value = serde_json::from_slice(&saved.stdout)?;
    assert_eq!(rows["results"][0]["name"], "caller");
    let list = project.run(&["manage", "cache-list", "--no-refresh", "--format", "json"])?;
    let listed: Value = serde_json::from_slice(&list.stdout)?;
    assert_eq!(listed["results"].as_array().unwrap().len(), 1);
    Ok(())
}

#[test]
fn cached_queries_skip_the_writer_lock() -> TestResult {
    let project = Project::new()?;
    project.write("pub fn original() {}")?;
    assert!(project.run(&["init"])?.status.success());
    project.write("pub fn changed() {}")?;
    assert!(project.run(&["init"])?.status.success());
    let directory = project.root.join(".kodstar");
    std::fs::write(
        project.home.join(".kodstar/config.toml"),
        "lock_timeout_ms = 100\n",
    )?;
    let writer = File::open(directory.join("writer.lock"))?;
    writer.lock()?;
    for args in [
        &["search", "inspect", "main.rs", "--no-refresh"][..],
        &["search", "status", "--no-refresh"],
        &["search", "impact", "main.rs", "--no-refresh"],
    ] {
        let mut command = project.command();
        let mut child = command
            .args(args)
            .stdout(std::process::Stdio::null())
            .spawn()?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if let Some(status) = child.try_wait()? {
                assert!(status.success(), "{args:?}");
                break;
            }
            if std::time::Instant::now() >= deadline {
                child.kill()?;
                child.wait()?;
                panic!("cached query waited for writer.lock");
            }
            thread::park_timeout(std::time::Duration::from_millis(5));
        }
    }
    let fresh = project.run(&["search", "inspect", "main.rs"])?;
    assert_eq!(fresh.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&fresh.stderr);
    assert!(
        stderr.contains("lock timeout") && stderr.contains("writer.lock"),
        "{stderr}"
    );
    drop(writer);
    assert!(
        project
            .run(&["search", "inspect", "main.rs"])?
            .status
            .success()
    );
    Ok(())
}

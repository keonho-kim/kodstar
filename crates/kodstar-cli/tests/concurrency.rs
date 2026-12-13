// Purpose: 다중 프로세스 초기화와 배타 잠금 중 저장 조회를 검증.
// Pattern: Integration Test.
// Usage: cargo test -p kodstar-cli --test concurrency.
// Related: crates/kodstar-cli/tests/support/mod.rs, crates/kodstar-core/src/infrastructure/history/mod.rs.

mod support;
use serde_json::Value;
use std::{fs::File, sync::Barrier, thread};
use support::{Project, TestResult};

#[test]
fn concurrent_initialization_publishes_one_identity() -> TestResult {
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
    let mut identities = std::collections::HashSet::new();
    for output in reports {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(result["history"]["checkpoint"], "c1");
        identities.insert(result["history"]["repository"].as_str().unwrap().to_owned());
    }
    assert_eq!(identities.len(), 1);
    Ok(())
}

#[test]
fn cached_queries_skip_writer_and_repository_locks() -> TestResult {
    let project = Project::new()?;
    project.write("pub fn original() {}")?;
    assert!(project.run(&["init"])?.status.success());
    project.write("pub fn changed() {}")?;
    assert!(project.run(&["init"])?.status.success());
    let directory = std::fs::read_dir(project.home.join(".kodstar"))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .find(|path| path.join("index.sqlite").is_file())
        .expect("project cache");
    assert!(project.run(&["impact", "--since", "c1"])?.status.success());
    std::fs::write(
        project.home.join(".kodstar/config.toml"),
        "lock_timeout_ms = 100\n",
    )?;
    let writer = File::open(directory.join("writer.lock"))?;
    writer.lock()?;
    let lock = File::open(project.root.join(".kodstar/repository.lock"))?;
    lock.lock()?;
    for args in [
        &["symbols", "main.rs", "--no-refresh"][..],
        &["status", "--no-refresh"],
        &["impact", "--since", "c1", "--no-refresh"],
        &["impact", "--since", "c2", "--no-refresh"],
        &["symbols", "main.rs", "--rev", "c1", "--no-refresh"],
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
                panic!("cached query waited for repository.lock");
            }
            thread::park_timeout(std::time::Duration::from_millis(5));
        }
    }
    let fresh = project.run(&["symbols", "main.rs"])?;
    assert_eq!(fresh.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&fresh.stderr);
    assert!(
        stderr.contains("lock timeout") && stderr.contains("repository.lock"),
        "{stderr}"
    );
    drop(lock);
    drop(writer);
    assert!(project.run(&["symbols", "main.rs"])?.status.success());
    Ok(())
}

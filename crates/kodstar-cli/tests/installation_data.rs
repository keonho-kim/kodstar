// Purpose: 이동·복제된 프로젝트 등록과 제거 전 데이터 보호 검증.
// Pattern: Integration Test.
// Usage: cargo test -p kodstar-cli --test installation_data.
// Related: crates/kodstar-cli/tests/support/mod.rs, crates/kodstar-core/src/application/engine.rs.

mod support;
use std::fs;
use support::*;

#[test]
fn uninstall_leaves_a_moved_project_untouched() -> TestResult {
    let project = Project::new()?;
    project.write("fn moved() {}")?;
    assert!(project.run(&["init"])?.status.success());
    let moved = project.home.join("moved-project");
    fs::rename(&project.root, &moved)?;
    let output = project
        .command()
        .current_dir(&moved)
        .args(["manage", "uninstall", "--yes"])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(moved.join(".kodstar/index.sqlite").is_file());
    assert!(moved.join("main.rs").exists());
    assert!(!project.home.join(".kodstar").exists());
    Ok(())
}

#[test]
fn separate_project_roots_have_independent_caches() -> TestResult {
    let project = Project::new()?;
    project.write("fn copied() {}")?;
    assert!(project.run(&["init"])?.status.success());
    let copy = project.home.join("copy");
    fs::create_dir(&copy)?;
    fs::copy(project.root.join("main.rs"), copy.join("main.rs"))?;
    let output = project
        .command()
        .current_dir(&copy)
        .args(["init", "--yes"])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let local = project.run(&["manage", "cache-list", "--no-refresh"])?;
    let rows: serde_json::Value = serde_json::from_slice(&local.stdout)?;
    assert_eq!(rows["results"].as_array().unwrap().len(), 1);
    let list = project.run(&[
        "manage",
        "cache-list",
        "--all",
        "--no-refresh",
        "--format",
        "json",
    ])?;
    let listed: serde_json::Value = serde_json::from_slice(&list.stdout)?;
    assert_eq!(listed["results"].as_array().unwrap().len(), 2);
    let output = project.run(&["manage", "uninstall", "--yes"])?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(project.root.join(".kodstar/index.sqlite").is_file());
    assert!(copy.join(".kodstar/index.sqlite").is_file());
    assert!(
        project
            .run(&["search", "inspect", "main.rs", "--no-refresh"])?
            .status
            .success()
    );
    assert!(copy.join("main.rs").exists());
    Ok(())
}

#[test]
fn unknown_global_files_block_removal_before_cache_deletion() -> TestResult {
    let project = Project::new()?;
    project.write("fn preserved() {}")?;
    assert!(project.run(&["init"])?.status.success());
    let note = project.home.join(".kodstar/user-note.txt");
    fs::write(&note, "keep me")?;
    assert!(
        !project
            .run(&["manage", "uninstall", "--yes"])?
            .status
            .success()
    );
    assert!(
        project
            .run(&["search", "inspect", "main.rs", "--no-refresh"])?
            .status
            .success()
    );
    assert_eq!(fs::read_to_string(&note)?, "keep me");
    fs::remove_file(note)?;
    assert!(
        project
            .run(&["manage", "uninstall", "--yes"])?
            .status
            .success()
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn uninstall_leaves_project_symlinks_untouched() -> TestResult {
    let project = Project::new()?;
    project.write("fn preserved() {}")?;
    assert!(project.run(&["init"])?.status.success());
    let link = project.root.join(".kodstar");
    fs::rename(&link, project.root.join("saved"))?;
    let target = project.home.join("absent");
    std::os::unix::fs::symlink(&target, &link)?;
    assert!(
        project
            .run(&["manage", "uninstall", "--yes"])?
            .status
            .success()
    );
    assert_eq!(fs::read_link(&link)?, target);
    Ok(())
}

#[test]
fn engine_api_rejects_filesystem_root_without_creating_data() -> TestResult {
    let project = Project::new()?;
    let cache = project.home.join("direct-engine-cache");
    let engine = kodstar_core::Engine::new(cache.clone())?;
    let result = engine.init(
        &kodstar_core::ProjectOptions::new("/".into()),
        kodstar_core::InitOptions::default(),
        &kodstar_core::Cancellation::default(),
        &mut |_| Ok(()),
    );
    assert!(result.is_err());
    assert!(!cache.exists());
    Ok(())
}

// Purpose: 프로젝트 저장소 발견과 다른 홈·중첩 루트·사용자 파일의 격리를 검증한다.
// Pattern: Integration Test.
// Usage: engine 테스트가 격리된 프로젝트에서 공개 API로 실행한다.
// Related: crates/kodstar-core/tests/support/mod.rs, crates/kodstar-core/src/infrastructure/project/storage.rs.

use crate::support::*;
use kodstar_core::*;
use std::fs;

#[test]
fn local_storage_is_discovered_without_the_original_user_catalog() -> TestResult {
    let p = Project::new()?;
    p.write("main.rs", "fn outer() {}")?;
    p.write("nested/src/main.rs", "fn inner() {}")?;
    let parent = p.build(false)?;
    let state = fs::canonicalize(&p.root)?.join(".kodstar");
    assert_eq!(std::path::Path::new(&parent.cache), state);
    assert!(state.join("project.json").is_file());
    assert!(state.join("inventory.sqlite").is_file());
    assert!(state.join("index.sqlite").is_file());
    assert!(!fs::read_dir(p.directory.join("cache"))?.any(|x| x.unwrap().path().is_dir()));
    let nested = p.root.join("nested");
    let child = p.engine.init(
        &ProjectOptions::new(nested.clone()),
        InitOptions::default(),
        &Cancellation::default(),
        &mut |_| Ok(()),
    )?;
    let mut opts = ProjectOptions::new(nested.join("src"));
    let engine = Engine::new(p.directory.join("different-home"))?;
    let run = |options: &ProjectOptions| {
        let mut sink = Collected::default();
        engine.execute(
            options,
            Command::Status {
                doctor: false,
                refresh: Refresh::None,
            },
            &Cancellation::default(),
            &mut sink,
        )?;
        Ok::<_, Error>(sink.metadata.unwrap().root.unwrap())
    };
    assert_eq!(run(&opts)?, child.root);
    opts.root = Some(p.root.clone());
    assert_eq!(run(&opts)?, parent.root);
    assert_eq!(p.build(false)?.generation, parent.generation);
    Ok(())
}

#[test]
fn project_configuration_overrides_global_but_not_explicit_settings() -> TestResult {
    let p = Project::new()?;
    fs::create_dir(p.directory.join("cache"))?;
    fs::write(
        p.directory.join("cache/config.toml"),
        "exclude=['other.rs']\n",
    )?;
    p.write("main.rs", "fn visible() {}")?;
    p.write("other.rs", "fn sibling() {}")?;
    p.write(".kodstar/config.toml", "exclude=['main.rs']\n")?;
    let first = p.build(false)?;
    assert_eq!(first.coverage.scanned_files, 1);
    assert!(
        p.query(Query::Symbols {
            file: "other.rs".into()
        })
        .is_ok()
    );
    let mut opts = p.options();
    opts.config = Some(p.directory.join("explicit.toml"));
    fs::write(opts.config.as_ref().unwrap(), "exclude=[]\n")?;
    let full = p.engine.init(
        &opts,
        InitOptions::default(),
        &Cancellation::default(),
        &mut |_| Ok(()),
    )?;
    assert_eq!(full.coverage.scanned_files, 2);
    p.cleanup(CacheRequest::Clean { all: false })?;
    assert!(!p.root.join(".kodstar/index.sqlite").exists());
    assert!(p.root.join(".kodstar/config.toml").exists());
    p.write(".kodstar/config.toml", "cache_ttl_days=0\n")?;
    assert!(p.build(false).is_err());
    Ok(())
}

#[test]
fn unowned_storage_and_links_are_never_used_for_sqlite_or_cleanup() -> TestResult {
    use std::os::unix::fs::symlink;
    let p = Project::new()?;
    p.write("main.rs", "fn target() {}")?;
    let state = p.root.join(".kodstar");
    let outside = p.directory.join("untouched");
    fs::create_dir(&outside)?;
    symlink(&outside, &state)?;
    assert!(p.build(false).is_err());
    assert_eq!(fs::read_dir(&outside)?.count(), 0);
    fs::remove_file(&state)?;
    fs::create_dir(&state)?;
    fs::write(state.join("index.sqlite"), b"user bytes")?;
    assert!(p.build(false).is_err());
    assert_eq!(fs::read(state.join("index.sqlite"))?, b"user bytes");
    assert!(!state.join("project.json").exists());
    fs::remove_file(state.join("index.sqlite"))?;
    p.build(false)?;
    let data = outside.join("private");
    fs::write(&data, b"preserve")?;
    for name in [
        "index.sqlite-wal",
        "inventory.sqlite-shm",
        "writer.lock",
        "project.json",
    ] {
        let target = state.join(name);
        let saved = state.join("backup");
        if target.exists() {
            fs::rename(&target, &saved)?;
        }
        symlink(&data, &target)?;
        assert!(p.build(false).is_err(), "{name}");
        assert_eq!(fs::read(&data)?, b"preserve");
        fs::remove_file(&target)?;
        if saved.exists() {
            fs::rename(&saved, &target)?;
        }
    }
    fs::hard_link(&data, state.join("inventory.sqlite-journal"))?;
    assert!(p.build(false).is_err());
    assert_eq!(fs::read(&data)?, b"preserve");
    Ok(())
}

#[test]
fn shared_cleanup_never_follows_a_replaced_root() -> TestResult {
    let p = Project::new()?;
    p.write("main.rs", "fn target() {}")?;
    p.build(false)?;
    let moved = p.directory.join("moved");
    fs::rename(&p.root, &moved)?;
    std::os::unix::fs::symlink(&moved, &p.root)?;
    p.cleanup(CacheRequest::Clean { all: true })?;
    assert!(moved.join(".kodstar/index.sqlite").is_file());
    fs::remove_file(&p.root)?;
    fs::create_dir(&p.root)?;
    fs::rename(moved.join(".kodstar"), p.root.join(".kodstar"))?;
    assert!(
        p.query(Query::Symbols {
            file: "main.rs".into()
        })
        .is_err()
    );
    assert!(p.engine.clone().bind_project(&p.root).is_err());
    p.cleanup(CacheRequest::Clean { all: true })?;
    assert!(p.root.join(".kodstar/index.sqlite").is_file());
    Ok(())
}

#[test]
fn moving_a_root_rebuilds_path_dependent_ids_and_rebinds_the_catalog() -> TestResult {
    let p = Project::new()?;
    p.write("src/lib.rs", "fn target(){} fn caller(){target();}")?;
    let first = p.build(false)?;
    let moved = p.directory.join("renamed");
    fs::rename(&p.root, &moved)?;
    let options = ProjectOptions::new(moved.join("src"));
    let query = Query::Refs {
        selector: selector("lib.rs", "target"),
    };
    let saved = QueryOptions {
        refresh: Refresh::None,
        ..Default::default()
    };
    assert!(
        p.engine
            .query(
                &options,
                &query,
                &saved,
                &Cancellation::default(),
                &mut Collected::default()
            )
            .is_err()
    );
    let mut sink = Collected::default();
    p.engine.query(
        &options,
        &query,
        &QueryOptions::default(),
        &Cancellation::default(),
        &mut sink,
    )?;
    assert_eq!(relationships(&sink)[0].source.name, "caller");
    let meta = sink.metadata.ok_or("metadata")?;
    assert_eq!(meta.generation, Some(first.generation + 1));
    assert_eq!(meta.root.as_deref(), moved.canonicalize()?.to_str());
    let mut list = Collected::default();
    p.engine.execute(
        &ProjectOptions::new(p.directory.clone()),
        Command::Cache {
            request: CacheRequest::List,
            refresh: Refresh::None,
        },
        &Cancellation::default(),
        &mut list,
    )?;
    assert!(matches!(&list.rows[..],[QueryRow::Cache(e)] if e.root==meta.root.unwrap()));
    Ok(())
}

#[test]
fn clean_preserves_project_settings_and_leases_across_independent_homes() -> TestResult {
    let p = Project::new()?;
    p.write("main.rs", "fn root(){}")?;
    p.build(false)?;
    let other = Engine::new(p.directory.join("another-home"))?;
    let marker = p.root.join(".kodstar/project.json");
    let registration = fs::read(&marker)?;
    let lock = fs::File::open(&marker)?;
    lock.lock_shared()?;
    let clean = || {
        let mut sink = Collected::default();
        other.execute(
            &p.options(),
            Command::Cache {
                request: CacheRequest::Clean { all: false },
                refresh: Refresh::None,
            },
            &Cancellation::default(),
            &mut sink,
        )?;
        Ok::<_, Error>(sink)
    };
    assert!(matches!(&clean()?.rows[..],[QueryRow::Cache(e)] if e.active && e.action=="keep"));
    drop(lock);
    assert!(matches!(&clean()?.rows[..],[QueryRow::Cache(e)] if e.action=="removed"));
    assert_eq!(fs::read(marker)?, registration);
    assert!(p.cleanup(CacheRequest::List)?.rows.is_empty());
    Ok(())
}

#[test]
fn a_broken_global_catalog_does_not_block_local_queries_or_cleanup() -> TestResult {
    let p = Project::new()?;
    p.write("lib.rs", "fn symbol() {}")?;
    p.build(false)?;
    let home = p.directory.join("cache");
    let registry = home.join("projects.sqlite");
    fs::write(&registry, b"unrecognized")?;
    fs::remove_file(home.join("gc-state.json"))?;
    assert_eq!(
        p.query(Query::Symbols {
            file: "lib.rs".into()
        })?
        .rows
        .len(),
        1
    );
    assert!(p.cleanup(CacheRequest::List).is_err());
    let cleaned = p.cleanup(CacheRequest::Clean { all: false })?;
    assert!(matches!(&cleaned.rows[..], [QueryRow::Cache(e)] if e.action == "removed"));
    let rebuilt = p.doctor()?;
    assert!(
        rebuilt
            .metadata
            .as_ref()
            .and_then(|m| m.maintenance.as_ref())
            .is_some_and(|m| !m.complete)
    );
    assert!(p.root.join(".kodstar/index.sqlite").is_file());
    assert_eq!(
        p.query(Query::Symbols {
            file: "lib.rs".into()
        })?
        .rows
        .len(),
        1
    );
    assert_eq!(fs::read(&registry)?, b"unrecognized");
    fs::rename(&registry, home.join("quarantined"))?;
    let before = rebuilt
        .metadata
        .and_then(|m| m.generation)
        .ok_or("missing generation")?;
    let published = p.build(false)?;
    assert_eq!(published.generation, before);
    let mut list = Collected::default();
    p.engine.execute(
        &ProjectOptions::new(p.directory.clone()),
        Command::Cache {
            request: CacheRequest::List,
            refresh: Refresh::None,
        },
        &Cancellation::default(),
        &mut list,
    )?;
    assert_eq!(list.rows.len(), 1);
    Ok(())
}

#[test]
fn invalid_gc_state_is_preserved_without_disabling_analysis() -> TestResult {
    let p = Project::new()?;
    let home = p.directory.join("cache");
    fs::create_dir(&home)?;
    let state = home.join("gc-state.json");
    fs::write(&state, b"not a gc state")?;
    p.write("lib.rs", "pub fn visible() {}")?;
    let report = p.build(false)?;
    assert!(report.maintenance.is_some_and(|m| !m.complete));
    assert_eq!(
        p.query(Query::Symbols {
            file: "lib.rs".into()
        })?
        .rows
        .len(),
        1
    );
    assert_eq!(fs::read(&state)?, b"not a gc state");
    Ok(())
}

#[test]
fn bound_queries_recheck_registration_and_equal_length_config_edits() -> TestResult {
    let p = Project::new()?;
    p.write("left.rs", "fn first(){}")?;
    p.write("next.rs", "fn second(){}")?;
    p.write(".kodstar/config.toml", "exclude=['left.rs']")?;
    p.build(false)?;
    let mut bound = p.engine.clone();
    assert!(bound.bind_project(&p.root)?);
    let mut opts = p.options();
    opts.root = Some(p.root.clone());
    let symbols = |file: &str| {
        let mut sink = Collected::default();
        bound.query(
            &opts,
            &Query::Symbols { file: file.into() },
            &QueryOptions::default(),
            &Cancellation::default(),
            &mut sink,
        )?;
        Ok::<_, Error>(sink)
    };
    assert_eq!(symbols("next.rs")?.rows.len(), 1);
    let path = p.root.join(".kodstar/config.toml");
    let modified = fs::metadata(&path)?.modified()?;
    p.write(".kodstar/config.toml", "exclude=['next.rs']")?;
    fs::File::open(&path)?.set_modified(modified)?;
    assert_eq!(symbols("left.rs")?.rows.len(), 1);
    assert!(symbols("next.rs").is_err());
    let marker = p.root.join(".kodstar/project.json");
    let bytes = fs::read(&marker)?;
    fs::write(&marker, vec![b'?'; bytes.len()])?;
    assert!(symbols("left.rs").is_err());
    fs::write(&marker, bytes)?;
    assert_eq!(symbols("left.rs")?.rows.len(), 1);
    Ok(())
}

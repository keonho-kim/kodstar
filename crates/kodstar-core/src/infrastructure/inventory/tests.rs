// Purpose: 원문을 보존하지 않는 인벤토리의 변경 검출·고정 읽기·경계 검증.
// Pattern: Integration Test.
// Usage: cargo test -p kodstar-core inventory.
// Related: crates/kodstar-core/src/infrastructure/inventory/mod.rs, crates/kodstar-core/src/infrastructure/inventory/source.rs.

use super::*;
use std::{fs, os::unix::fs::symlink, rc::Rc};

#[test]
fn readers_reject_changed_sources_and_never_follow_replaced_parents()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let root = base.join("project");
    let cache = base.join("cache");
    fs::create_dir_all(root.join("src"))?;
    fs::create_dir(&cache)?;
    let file = root.join("src/a.rs");
    fs::write(&file, b"fn first() {}")?;
    let cancel = Cancellation::default();
    let inventory = refresh(&root, &cache, &cache, &Settings::default(), false, &cancel)?;
    let view = Rc::new(inventory.open(&cancel)?);
    let source = inputs::Reader::new(&view)?.get(Path::new("src/a.rs"))?;
    assert_eq!(source.read(128, &cancel)?, b"fn first() {}");
    fs::write(&file, b"fn other() {}")?;
    assert!(source.read(128, &cancel).is_err());
    fs::write(&file, b"fn first() {}")?;
    fs::rename(root.join("src"), base.join("outside"))?;
    symlink(base.join("outside"), root.join("src"))?;
    assert!(source.read(128, &cancel).is_err());
    let updated = refresh(&root, &cache, &cache, &Settings::default(), false, &cancel)?;
    assert_ne!(updated.token(), inventory.token());
    assert!(inventory.open(&cancel).is_err());
    let latest = Rc::new(updated.open(&cancel)?);
    assert!(
        inputs::Reader::new(&latest)?
            .get(Path::new("src/a.rs"))
            .is_err()
    );
    fs::rename(&root, base.join("old"))?;
    fs::create_dir(&root)?;
    assert!(updated.open(&cancel).is_err());
    Ok(())
}

#[test]
fn repeated_scans_keep_only_the_latest_delta_and_do_not_copy_source_text()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let root = base.join("project");
    let cache = base.join("cache");
    fs::create_dir(&root)?;
    fs::create_dir(&cache)?;
    let cancel = Cancellation::default();
    let update = |verify| refresh(&root, &cache, &cache, &Settings::default(), verify, &cancel);
    let marker = b"original text which must not be preserved";
    fs::write(root.join("a.rs"), marker)?;
    let first = update(false)?;
    assert_eq!(first.token(), update(true)?.token());
    // Simulate a file system reporting a matching stamp for different bytes.
    fs::write(root.join("a.rs"), vec![b'x'; marker.len()])?;
    let stamp = source::stamp(&fs::metadata(root.join("a.rs"))?);
    let db = connect(&cache.join("inventory.sqlite"), true)?;
    db.execute("UPDATE snapshot_files SET stamp=?1", [stamp])?;
    drop(db);
    assert_eq!(first.token(), update(false)?.token());
    assert_ne!(first.token(), update(true)?.token());
    fs::write(root.join("b.rs"), marker)?;
    let second = update(false)?;
    assert_ne!(first.token(), second.token());
    assert_eq!(second.token(), update(false)?.token());
    fs::remove_file(root.join("a.rs"))?;
    let third = update(false)?;
    let view = third.open(&cancel)?;
    let prior: String = view.query_row("SELECT prior FROM manifest", [], |r| r.get(0))?;
    assert_eq!(prior, second.token());
    let delta: Vec<(Vec<u8>, i32)> = view
        .prepare("SELECT path,kind FROM snapshot_changes")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(delta, [(b"a.rs".to_vec(), -1)]);
    for item in fs::read_dir(&cache)? {
        assert!(
            !fs::read(item?.path())?
                .windows(marker.len())
                .any(|w| w == marker)
        );
    }
    Ok(())
}

#[test]
fn ordinary_refresh_detects_edits_and_new_files_in_previously_empty_directories()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let root = base.join("project");
    let cache = base.join("cache");
    fs::create_dir_all(root.join("src/sub"))?;
    fs::create_dir(&cache)?;
    fs::write(root.join("src/main.rs"), "fn first() {}")?;
    let cancel = Cancellation::default();
    let update = || refresh(&root, &cache, &cache, &Settings::default(), false, &cancel);
    let initial = update()?;
    assert_eq!(initial.token(), update()?.token());
    fs::write(root.join("src/main.rs"), "fn other() {}")?;
    let edited = update()?;
    assert_ne!(initial.token(), edited.token());
    let view = Rc::new(edited.open(&cancel)?);
    assert_eq!(
        inputs::Reader::new(&view)?
            .get(Path::new("src/main.rs"))?
            .read(64, &cancel)?,
        b"fn other() {}"
    );
    fs::write(root.join("src/sub/new.rs"), "fn added() {}")?;
    let added = update()?;
    assert_ne!(edited.token(), added.token());
    let view = Rc::new(added.open(&cancel)?);
    assert_eq!(
        inputs::Reader::new(&view)?
            .get(Path::new("src/sub/new.rs"))?
            .read(64, &cancel)?,
        b"fn added() {}"
    );
    Ok(())
}

#[test]
fn ignore_sources_and_requested_exclusions_reselect_existing_inputs()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let root = base.join("project");
    let cache = base.join("cache");
    let member = root.join("src");
    fs::create_dir_all(&member)?;
    fs::create_dir_all(root.join(".git/info"))?;
    fs::create_dir(&cache)?;
    fs::write(member.join("api.rs"), "fn api() {}")?;
    let cancel = Cancellation::default();
    let defaults = Settings::default();
    let visible = |home: &Path, settings: &Settings| -> Result<bool> {
        let current = refresh(&root, home, &cache, settings, false, &cancel)?;
        let view = Rc::new(current.open(&cancel)?);
        let mut reader = inputs::Reader::new(&view)?;
        match reader.get(Path::new("src/api.rs")) {
            Ok(_) => Ok(true),
            Err(e) if e.kind == crate::domain::diagnostics::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    };
    let includes = || visible(&cache, &defaults);
    assert!(includes()?);
    for rule in [
        root.join(".gitignore"),
        root.join(".git/info/exclude"),
        member.join(".ignore"),
        base.join(".ignore"),
    ] {
        fs::write(&rule, "missing.rs\n")?;
        assert!(includes()?);
        fs::write(&rule, "api.rs\n")?;
        assert!(!includes()?, "{}", rule.display());
        fs::remove_file(&rule)?;
        assert!(includes()?);
    }
    assert!(!visible(&member, &defaults)?);
    assert!(includes()?);
    let excluded = Settings {
        exclude: vec!["src".into()],
        ..Settings::default()
    };
    assert!(!visible(&cache, &excluded)?);
    assert!(includes()?);
    Ok(())
}

#[test]
fn a_replaced_inventory_path_cannot_bypass_exclusions()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let root = base.join("project");
    let cache = base.join("cache");
    fs::create_dir(&root)?;
    fs::create_dir(&cache)?;
    fs::write(root.join("tracked.rs"), "fn tracked() {}")?;
    fs::write(root.join("hidden.rs"), "fn excluded() {}")?;
    let settings = Settings {
        exclude: vec!["hidden.rs".into()],
        ..Settings::default()
    };
    let cancel = Cancellation::default();
    let scan = || refresh(&root, &cache, &cache, &settings, false, &cancel);
    scan()?;
    let db = connect(&cache.join("inventory.sqlite"), true)?;
    db.execute(
        "UPDATE snapshot_files SET path=?1",
        [b"hidden.rs".as_slice()],
    )?;
    drop(db);
    let view = Rc::new(scan()?.open(&cancel)?);
    let mut input = inputs::Reader::new(&view)?;
    assert!(input.get(Path::new("hidden.rs")).is_err());
    assert_eq!(
        input.get(Path::new("tracked.rs"))?.read(128, &cancel)?,
        b"fn tracked() {}"
    );
    Ok(())
}

#[test]
fn fixture_vendor_files_follow_ignore_rules_and_refresh_without_including_dependencies()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let root = base.join("project");
    let cache = base.join("cache");
    fs::create_dir(&cache)?;
    let fixture = "tests/Fixtures/migrations/vendor";
    let path = "tests/Fixtures/migrations/vendor/migration.php";
    for parent in [fixture, "vendor", "services/api/vendor"] {
        fs::create_dir_all(root.join(parent))?;
        fs::write(root.join(parent).join("migration.php"), "")?;
    }
    let cancel = Cancellation::default();
    let visible = |settings: &Settings| -> Result<bool> {
        let current = refresh(&root, &cache, &cache, settings, false, &cancel)?;
        let view = Rc::new(current.open(&cancel)?);
        let mut reader = inputs::Reader::new(&view)?;
        for dep in ["vendor/migration.php", "services/api/vendor/migration.php"] {
            assert!(
                matches!(reader.get(Path::new(dep)),Err(e) if e.kind==crate::ErrorKind::NotFound)
            );
        }
        match reader.get(Path::new(path)) {
            Ok(_) => Ok(true),
            Err(e) if e.kind == crate::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    };
    let default = Settings::default();
    assert!(visible(&default)?);
    fs::write(root.join(".gitignore"), "vendor/\n")?;
    assert!(!visible(&default)?);
    fs::write(root.join(".gitignore"), "/vendor/\n")?;
    assert!(visible(&default)?);
    assert!(!visible(&Settings {
        exclude: vec![fixture.into()],
        ..Settings::default()
    })?);
    fs::remove_file(root.join(path))?;
    assert!(!visible(&default)?);
    Ok(())
}

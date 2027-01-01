// Purpose: 관리 캐시의 소유권 확인과 제한된 삭제.
// Pattern: Filesystem Adapter.
// Usage: application installation이 exclusive 실행 lease를 소유하고 호출.
// Related: crates/kodstar-core/src/infrastructure/installation/mod.rs, crates/kodstar-core/src/infrastructure/cache/inspection.rs.

use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use crate::infrastructure::cache::registry;
use crate::infrastructure::cache::{CacheStore, legacy};

use std::{fs, path::Path};

const HOME_FILES: &[&str] = &[
    "config.toml",
    "gc-state.json",
    "gc.lock",
    "registry.lock",
    "installation.lock",
    "install.json",
    "projects.sqlite",
    "projects.sqlite-journal",
];
pub(crate) fn run(store: &CacheStore, cancel: &Cancellation) -> Result<()> {
    let path = store.home.join("projects.sqlite");
    if path.exists() {
        registry::open(store, registry::Access::List)?;
    }
    home(store, false, cancel)?;
    home(store, true, cancel)?;
    // Cache removal uses this lock, so unlink it after the last cache has gone.
    let registry_lock = store.home.join("registry.lock");
    if registry_lock
        .try_exists()
        .map_err(|e| Error::io("inspect final registry lock", &registry_lock, e))?
    {
        regular(&registry_lock)?;
        remove_file(&registry_lock)?;
    }
    Ok(())
}

fn remove_file(path: &Path) -> Result<()> {
    fs::remove_file(path)
        .map_err(|e| Error::io("remove owned data; uninstall may be partial", path, e))
}

fn regular(path: &Path) -> Result<()> {
    let m = fs::symlink_metadata(path).map_err(|e| Error::io("inspect uninstall file", path, e))?;
    if !m.is_file() || m.file_type().is_symlink() {
        return Err(Error::operation(format!(
            "unknown data was preserved: {}",
            path.display()
        )));
    }
    Ok(())
}

fn home(store: &CacheStore, remove: bool, cancel: &Cancellation) -> Result<()> {
    let entries = fs::read_dir(&store.home)
        .map_err(|e| Error::io("inspect uninstall contents", &store.home, e))?;
    for entry in entries {
        cancel.check()?;
        let entry = entry.map_err(|e| Error::caused_by("read application home", e))?;
        let os_name = entry.file_name();
        let name = os_name
            .to_str()
            .ok_or_else(|| Error::operation("unknown application data was preserved"))?;
        if HOME_FILES.contains(&name) {
            regular(&entry.path())?;
            if remove && !matches!(name, "installation.lock" | "install.json" | "registry.lock") {
                remove_file(&entry.path())?;
            }
        } else if legacy::is_key(name) {
            legacy::uninstall(store, &entry.path(), remove, cancel)?;
        } else {
            return Err(Error::operation(format!(
                "unknown application data was preserved: {}",
                entry.path().display()
            )));
        }
    }
    Ok(())
}

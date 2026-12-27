// Purpose: 파일 이벤트를 경로 대기열 없이 변경·재스캔 신호로 합침.
// Pattern: Filesystem Adapter.
// Usage: application watch 실행이 수명 동안 adapter를 소유.
// Related: crates/kodstar-core/src/application/execution/watch.rs, crates/kodstar-core/src/infrastructure/watch/macos.rs.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos::Watcher;
#[cfg(not(target_os = "macos"))]
use notify::RecommendedWatcher as Watcher;

use crate::domain::diagnostics::{Error, Result};
use crate::infrastructure::scan::policy::Policy;
use std::path::Path;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

pub(crate) struct Changes {
    watcher: Option<Watcher>,
    signal: Arc<Signal>,
}

struct Signal {
    policy: Policy,
    dirty: AtomicBool,
    error: Mutex<Option<String>>,
}

impl Signal {
    fn event<'a>(
        &self,
        paths: impl IntoIterator<Item = &'a Path>,
        directory: bool,
        overflow: bool,
    ) {
        if overflow {
            self.rescan("filesystem event overflow requested a metadata rescan".into());
            return;
        }
        let mut paths = paths.into_iter().peekable();
        if paths.peek().is_none() || paths.any(|path| self.policy.accepts(path, directory)) {
            self.dirty.store(true, Ordering::Release);
        }
    }

    fn rescan(&self, mut text: String) {
        if let Ok(mut message) = self.error.lock() {
            text.truncate(text.floor_char_boundary(4096));
            *message = Some(text);
        }
        self.dirty.store(true, Ordering::Release);
    }
}

impl Changes {
    pub(crate) fn start(root: &Path, cache_home: &Path, excludes: &[String]) -> Result<Self> {
        let cache_home = cache_home
            .canonicalize()
            .map_err(|error| Error::caused_by("resolve watched cache exclusion", error))?;
        let signal = Arc::new(Signal {
            policy: Policy::new(root, &cache_home, excludes)?,
            dirty: AtomicBool::new(false),
            error: Mutex::new(None),
        });
        // FSEvents requires UTF-8 paths. Preserve metadata polling for other roots.
        let watcher = if cfg!(target_os = "macos") && root.to_str().is_none() {
            None
        } else {
            Some(start(root, Arc::clone(&signal))?)
        };
        Ok(Self { watcher, signal })
    }

    pub(crate) fn take_changes(&self) -> bool {
        self.signal.dirty.swap(false, Ordering::AcqRel)
    }
    pub(crate) fn polling_only(&self) -> bool {
        self.watcher.is_none()
    }
    pub(crate) fn take_error(&self) -> Result<Option<String>> {
        self.signal
            .error
            .lock()
            .map(|mut error| error.take())
            .map_err(|_| Error::operation("watch error state lock poisoned"))
    }
}

#[cfg(target_os = "macos")]
use macos::start;

#[cfg(not(target_os = "macos"))]
fn start(root: &Path, signal: Arc<Signal>) -> Result<Watcher> {
    use notify::{
        Event, EventKind, RecursiveMode, Watcher,
        event::{CreateKind, RemoveKind},
    };
    let mut watcher =
        notify::recommended_watcher(move |result: notify::Result<Event>| match result {
            Ok(event) => {
                if !event.need_rescan() && matches!(event.kind, EventKind::Access(_)) {
                    return;
                }
                let directory = matches!(
                    event.kind,
                    EventKind::Create(CreateKind::Folder) | EventKind::Remove(RemoveKind::Folder)
                );
                signal.event(
                    event.paths.iter().map(|p| p.as_path()),
                    directory,
                    event.need_rescan(),
                );
            }
            Err(error) => signal.rescan(error.to_string()),
        })
        .map_err(|error| Error::caused_by("initialize filesystem watcher", error))?;
    watcher
        .watch(root, RecursiveMode::Recursive)
        .map_err(|error| Error::caused_by("watch project directory", error))?;
    Ok(watcher)
}

#[cfg(test)]
mod tests;

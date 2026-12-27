// Purpose: 루트와 등록 프로젝트 선택.
// Pattern: Simple Module.
// Usage: Engine이 작업 시작 전에 호출.
// Related: crates/kodstar-core/src/application/engine.rs, crates/kodstar-core/src/application/workspace/settings.rs.

//! Project selection, configuration precedence, ignore policy, and module boundaries.

pub(crate) mod settings;

use settings::{Settings, SettingsOverrides};

use std::path::{Path, PathBuf};

use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, Result};
use crate::infrastructure::cache::paths::canonical_directory;
use crate::infrastructure::{cache::CacheStore, installation};

#[derive(Clone, Debug)]
pub struct ProjectOptions {
    pub cwd: PathBuf,
    pub root: Option<PathBuf>,
    pub config: Option<PathBuf>,
    pub overrides: SettingsOverrides,
}

impl ProjectOptions {
    pub fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            root: None,
            config: None,
            overrides: SettingsOverrides::default(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct SelectedProject {
    pub root: PathBuf,
    pub cwd: PathBuf,
    pub settings: Settings,
    pub auto_jobs: bool,
    pub snapshot: Option<crate::infrastructure::inventory::Snapshot>,
    pub identity: String,
}

pub(crate) enum Selection<'a> {
    Init(Option<&'a Path>),
    Existing,
    Cache,
}

pub(crate) fn select(
    store: &CacheStore,
    options: &ProjectOptions,
    selection: Selection<'_>,
    cancel: &Cancellation,
) -> Result<SelectedProject> {
    cancel.check()?;
    let cwd = canonical_directory(&options.cwd)?;
    let explicit = options
        .root
        .as_ref()
        .map(|root| canonical_directory(&cwd.join(root)))
        .transpose()?;
    let build_path = match selection {
        Selection::Init(Some(path)) => Some(canonical_directory(&cwd.join(path))?),
        _ => None,
    };
    if let (Some(root), Some(path)) = (&explicit, &build_path)
        && root != path
    {
        return Err(Error::argument(
            "init path and --root refer to different projects",
        ));
    }
    let (root, registered) = if let Some(root) = explicit.or(build_path) {
        (root, None)
    } else if matches!(selection, Selection::Init(_)) {
        (cwd.clone(), None)
    } else {
        let (root, id) = installation::locate(store, &cwd, cancel)?.ok_or_else(|| {
            Error::not_found("no registered project found; run kodstar init first")
        })?;
        (root, Some(id))
    };
    let identity = installation::project_identity(&root)?;
    if let Some((expected, bound)) = &store.bound
        && (identity != bound.as_ref()
            || &root != expected
            || options.config.is_some()
            || cwd != root
            || matches!(selection, Selection::Init(Some(_))))
    {
        return Err(Error::argument("request outside bound project"));
    }
    if matches!(selection, Selection::Init(_)) && root.parent().is_none() {
        return Err(Error::argument(
            "refusing to initialize the filesystem root; choose a project directory",
        ));
    }
    if matches!(selection, Selection::Existing)
        && !match registered {
            Some(id) => id == identity,
            None => installation::registered(store, &root, &identity)?,
        }
    {
        return Err(Error::not_found(
            "project not registered; run kodstar init first",
        ));
    }
    let config = options.config.as_ref().map(|path| cwd.join(path));
    let (settings, auto_jobs) = Settings::load(&store.home, config.as_deref(), &options.overrides)?;
    cancel.set_lock_timeout(settings.lock_timeout_ms);
    Ok(SelectedProject {
        root,
        cwd,
        settings,
        auto_jobs,
        snapshot: None,
        identity,
    })
}

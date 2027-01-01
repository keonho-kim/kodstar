// Purpose: 루트와 등록 프로젝트 선택.
// Pattern: Simple Module.
// Usage: Engine이 작업 시작 전에 호출.
// Related: crates/kodstar-core/src/application/engine.rs, crates/kodstar-core/src/application/workspace/settings.rs.

//! Project selection, configuration precedence, ignore policy, and module boundaries.

pub(super) mod config;
pub(crate) mod settings;

use settings::{Settings, SettingsOverrides};

use std::path::{Path, PathBuf};

use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, Result};
use crate::infrastructure::filesystem::canonical_directory;
use crate::infrastructure::{cache::CacheStore, project};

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
    pub initialized: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Selection<'a> {
    Init(Option<&'a Path>),
    Existing,
    Cache,
}

pub(super) struct Location {
    pub root: PathBuf,
    pub identity: String,
    pub initialized: bool,
    cwd: PathBuf,
}

pub(super) fn locate(
    store: &CacheStore,
    options: &ProjectOptions,
    selection: Selection<'_>,
    cancel: &Cancellation,
) -> Result<Location> {
    cancel.check()?;
    let cwd = canonical_directory(&options.cwd)?;
    let resolve = |path: &Path| {
        if path == cwd || path == Path::new(".") {
            Ok(cwd.clone())
        } else {
            canonical_directory(&cwd.join(path))
        }
    };
    let explicit = options.root.as_deref().map(resolve).transpose()?;
    let build_path = match selection {
        Selection::Init(Some(path)) => Some(resolve(path)?),
        _ => None,
    };
    if let (Some(root), Some(path)) = (&explicit, &build_path)
        && root != path
    {
        return Err(Error::argument(
            "init path and --root refer to different projects",
        ));
    }
    let (root, initialized) = if let Some(root) = explicit.or(build_path) {
        let initialized = project::present(&root)?;
        (root, initialized)
    } else if matches!(selection, Selection::Init(_)) {
        (cwd.clone(), project::present(&cwd)?)
    } else {
        let root = project::locate(&cwd, cancel)?.ok_or_else(|| {
            Error::not_found("no project-local .kodstar registration found; run kodstar init first")
        })?;
        (root, true)
    };
    store.check_root(&root)?;
    let identity = crate::infrastructure::filesystem::project_identity(&root)?;
    if let Some(bound) = &store.bound
        && (identity != bound.identity
            || root != bound.root
            || options.config.is_some()
            || cwd != root
            || matches!(selection, Selection::Init(Some(_))))
    {
        return Err(Error::argument("request outside bound project"));
    }
    if !initialized && matches!(selection, Selection::Existing) {
        return Err(Error::not_found(
            "project not initialized; run kodstar init first",
        ));
    }
    Ok(Location {
        root,
        identity,
        initialized,
        cwd,
    })
}

pub(super) fn select(
    engine: &crate::Engine,
    options: &ProjectOptions,
    selection: Selection<'_>,
    cancel: &Cancellation,
) -> Result<SelectedProject> {
    let Location {
        root,
        identity,
        initialized,
        cwd,
    } = locate(&engine.cache, options, selection, cancel)?;
    let (settings, auto_jobs) = load_settings(
        engine,
        options,
        &root,
        &cwd,
        !matches!(selection, Selection::Cache),
        cancel,
    )?;
    Ok(SelectedProject {
        root,
        cwd,
        settings,
        auto_jobs,
        snapshot: None,
        identity,
        initialized,
    })
}

pub(super) fn load_settings(
    engine: &crate::Engine,
    options: &ProjectOptions,
    root: &Path,
    cwd: &Path,
    local_config: bool,
    cancel: &Cancellation,
) -> Result<(Settings, bool)> {
    let local = local_config.then(|| project::configuration(root));
    let config = options.config.as_ref().map(|path| cwd.join(path));
    let (settings, auto_jobs) = engine.configurations.load(
        &engine.cache.home,
        local.as_deref(),
        config.as_deref(),
        &options.overrides,
    )?;
    cancel.set_lock_timeout(settings.lock_timeout_ms);
    Ok((settings, auto_jobs))
}

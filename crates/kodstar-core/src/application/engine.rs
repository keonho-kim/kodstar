// Purpose: 엔진 생성과 프로젝트 경로·디렉터리 식별자 바인딩.
// Pattern: Composition Root.
// Usage: CLI와 서버가 Engine을 만들고 MCP가 작업 루트를 고정.
// Related: crates/kodstar-core/src/application/execution/mod.rs, crates/kodstar-core/src/application/execution/commands.rs.

use std::path::PathBuf;

use super::execution::refresh::Refreshes;
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, Result};
use crate::infrastructure::{cache::CacheStore, project};

/// An engine handle contains configuration paths, not a resident source graph or parser pool.
#[derive(Clone, Debug)]
pub struct Engine {
    pub(crate) cache: CacheStore,
    pub(super) refreshes: Refreshes,
    pub(super) configurations: super::workspace::config::Loader,
    pub(super) building: std::sync::Arc<super::execution::demand::Building>,
    pub(super) functions: std::sync::Arc<super::analysis::graph::rules::Memo>,
    pub(super) probe: crate::infrastructure::inventory::probe::Probe,
    pub(super) readers: crate::infrastructure::index::idle::Readers,
}

impl Engine {
    pub fn new(cache_home: PathBuf) -> Result<Self> {
        if !cache_home.is_absolute() {
            return Err(Error::argument("cache home must be an absolute path"));
        }
        // Normalize only ancestors. A fresh HOME may not exist yet, and
        // SQLite NOFOLLOW also rejects aliases such as /var on macOS.
        let mut ancestor = cache_home
            .parent()
            .ok_or_else(|| Error::argument("missing home parent"))?;
        let cache_home = loop {
            match ancestor.canonicalize() {
                Ok(real) => {
                    let suffix = cache_home
                        .strip_prefix(ancestor)
                        .map_err(|_| Error::argument("invalid application home"))?;
                    if suffix
                        .components()
                        .any(|c| !matches!(c, std::path::Component::Normal(_)))
                    {
                        return Err(Error::argument("ambiguous application home"));
                    }
                    break real.join(suffix);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    ancestor = ancestor
                        .parent()
                        .ok_or_else(|| Error::io("resolve home", ancestor, e))?;
                }
                Err(e) => return Err(Error::io("resolve application home", ancestor, e)),
            }
        };
        Ok(Self {
            refreshes: Default::default(),
            configurations: Default::default(),
            readers: Default::default(),
            probe: Default::default(),
            functions: Default::default(),
            building: Default::default(),
            cache: CacheStore {
                home: cache_home,
                bound: None,
            },
        })
    }

    /// Pin the requested directory even before initialization. Returns whether
    /// a valid project marker exists. Subsequent commands recheck the same
    /// canonical root and directory identity before opening project storage.
    pub fn bind_project(&mut self, root: &std::path::Path) -> Result<bool> {
        use crate::infrastructure::filesystem;
        let root = filesystem::canonical_directory(root)?;
        self.cache.check_root(&root)?;
        let identity = filesystem::project_identity(&root)?;
        let bound = match &self.cache.bound {
            Some(current) if current.root == root && current.identity == identity => {
                current.clone()
            }
            Some(_) => return Err(Error::operation("bound project directory changed")),
            None => std::sync::Arc::new(project::Binding::new(root, identity)),
        };
        let registered = project::present(&bound.root)?;
        if registered {
            project::storage::ProjectCache::acquire(
                &bound.root,
                &bound.identity,
                true,
                Some(&bound),
                &Cancellation::default(),
            )?;
        }
        self.cache.bound = Some(bound);
        Ok(registered)
    }

    pub fn from_environment() -> Result<Self> {
        let home = std::env::var_os("HOME");
        let home = home.ok_or_else(|| Error::operation("user home directory is unavailable"))?;
        Self::new(PathBuf::from(home).join(crate::domain::source::PROJECT_STORAGE))
    }
}

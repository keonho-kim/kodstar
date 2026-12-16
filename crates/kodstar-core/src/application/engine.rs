// Purpose: 엔진 생성과 프로젝트 경로·저장소 식별자 바인딩.
// Pattern: Composition Root.
// Usage: CLI와 서버가 Engine을 만들고 MCP가 작업 루트를 고정.
// Related: crates/kodstar-core/src/application/execution/mod.rs, crates/kodstar-core/src/application/execution/commands.rs.

use std::path::PathBuf;

use super::execution::refresh::Refreshes;
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, Result};
use crate::infrastructure::cache::CacheStore;

/// An engine handle contains configuration paths, not a resident source graph or parser pool.
#[derive(Clone, Debug)]
pub struct Engine {
    pub(crate) cache: CacheStore,
    pub(super) refreshes: Refreshes,
}

impl Engine {
    pub fn new(cache_home: PathBuf) -> Result<Self> {
        if !cache_home.is_absolute() {
            return Err(Error::argument("cache home must be an absolute path"));
        }
        Ok(Self {
            refreshes: Default::default(),
            cache: CacheStore {
                home: cache_home,
                bound: None,
            },
        })
    }

    /// Pin tool requests to an initialized root. Pending checkouts require local recovery.
    pub fn bind_project(&mut self, root: &std::path::Path) -> Result<()> {
        let root = crate::infrastructure::cache::paths::canonical_directory(root)?;
        let repository = crate::infrastructure::history::Repository::for_binding(
            &root,
            &Cancellation::default(),
        )?;
        let identity = repository.identity()?;
        repository.check_binding(&identity)?;
        self.cache.bound = Some((root, identity.into()));
        Ok(())
    }
    /// Create and pin a new history only if the intended directory still has no database.
    /// The caller must obtain consent first, then run init to capture the first generation.
    pub fn bind_new_project(
        &mut self,
        root: &std::path::Path,
        cancel: &Cancellation,
    ) -> Result<()> {
        let canonical = crate::infrastructure::cache::paths::canonical_directory(root)?;
        if root != canonical || root.parent().is_none() || self.cache.bound.is_some() {
            return Err(Error::argument(
                "cannot create history outside the selected root",
            ));
        }
        let repository = crate::infrastructure::history::Repository::create_new(root, cancel)?;
        let identity = repository.identity()?;
        self.cache.bound = Some((canonical, identity.clone().into()));
        crate::infrastructure::installation::register(&self.cache, root, &identity)
    }

    pub fn from_environment() -> Result<Self> {
        let home = std::env::var_os("HOME");
        let home = home.ok_or_else(|| Error::operation("user home directory is unavailable"))?;
        Self::new(PathBuf::from(home).join(".kodstar"))
    }
}

// Purpose: 엔진 생성과 프로젝트 경로·디렉터리 식별자 바인딩.
// Pattern: Composition Root.
// Usage: CLI와 서버가 Engine을 만들고 MCP가 작업 루트를 고정.
// Related: crates/kodstar-core/src/application/execution/mod.rs, crates/kodstar-core/src/application/execution/commands.rs.

use std::path::PathBuf;

use super::execution::refresh::Refreshes;
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, Result};
use crate::infrastructure::{cache::CacheStore, installation};

/// An engine handle contains configuration paths, not a resident source graph or parser pool.
#[derive(Clone, Debug)]
pub struct Engine {
    pub(crate) cache: CacheStore,
    pub(super) refreshes: Refreshes,
    pub(super) readers: crate::infrastructure::index::idle::Readers,
}

impl Engine {
    pub fn new(cache_home: PathBuf) -> Result<Self> {
        if !cache_home.is_absolute() {
            return Err(Error::argument("cache home must be an absolute path"));
        }
        Ok(Self {
            refreshes: Default::default(),
            readers: Default::default(),
            cache: CacheStore {
                home: cache_home,
                bound: None,
            },
        })
    }

    /// Pin requests to the registered directory, including its filesystem identity.
    pub fn bind_project(&mut self, root: &std::path::Path) -> Result<()> {
        let root = crate::infrastructure::cache::paths::canonical_directory(root)?;
        let identity = installation::project_identity(&root)?;
        self.cache.bound = Some((root.clone(), identity.as_str().into()));
        if !installation::registered(&self.cache, &root, &identity)? {
            return Err(Error::not_found(
                "project not registered; run kodstar init first",
            ));
        }
        Ok(())
    }

    /// Bind a new project after confirmation. Init registers and indexes it.
    pub fn bind_new_project(
        &mut self,
        root: &std::path::Path,
        cancel: &Cancellation,
    ) -> Result<()> {
        cancel.check()?;
        let canonical = crate::infrastructure::cache::paths::canonical_directory(root)?;
        let identity = installation::project_identity(root)?;
        if root != canonical
            || root.parent().is_none()
            || self
                .cache
                .bound
                .as_ref()
                .is_some_and(|(expected, id)| expected != root || id.as_ref() != identity)
            || installation::registered(&self.cache, root, &identity)?
        {
            return Err(Error::operation("initialization target changed"));
        }
        self.cache.bound = Some((canonical, identity.into()));
        Ok(())
    }

    pub fn from_environment() -> Result<Self> {
        let home = std::env::var_os("HOME");
        let home = home.ok_or_else(|| Error::operation("user home directory is unavailable"))?;
        Self::new(PathBuf::from(home).join(".kodstar"))
    }
}

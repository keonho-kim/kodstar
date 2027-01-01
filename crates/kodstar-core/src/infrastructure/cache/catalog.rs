// Purpose: 프로젝트별 사용량을 확인하고 여러 프로젝트의 정리 순서를 결정한다.
// Pattern: Bounded Catalog.
// Usage: 단일 프로젝트는 표식 하나만 열며 전역 관리 요청만 공용 목록을 순회한다.
// Related: crates/kodstar-core/src/infrastructure/cache/registry.rs, crates/kodstar-core/src/infrastructure/cache/catalog/spill.rs.

mod spill;
use super::{
    CacheStore,
    inspection::{self, Inspection, ScanBudget},
    legacy,
    paths::encoding,
    registry,
};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
    results::CacheEntry,
};
use crate::infrastructure::project::{self, storage::ProjectCache};
use std::path::{Path, PathBuf};

pub(super) enum Owner {
    Local(String),
    Legacy,
}

pub(crate) struct Record {
    pub root: PathBuf,
    pub(super) owner: Owner,
    pub(super) directory: PathBuf,
    pub(crate) state: Inspection,
    pub last_used: u64,
    pub active: bool,
}

impl Record {
    pub(crate) fn entry(&self, action: &'static str) -> CacheEntry {
        CacheEntry {
            root: self.root.to_string_lossy().into_owned(),
            root_encoding: encoding(&self.root),
            cache: self.directory.to_string_lossy().into_owned(),
            cache_encoding: encoding(&self.directory),
            bytes: self.state.bytes,
            last_used: self.last_used,
            active: self.active,
            bytes_complete: self.state.bytes_complete,
            action,
            reason: self.state.reason,
        }
    }

    fn local(
        root: PathBuf,
        identity: String,
        cancel: &Cancellation,
        budget: Option<&mut ScanBudget>,
    ) -> Result<Option<Self>> {
        if !project::present(&root)? {
            return Ok(None);
        }
        let directory = project::directory(&root);
        let idle = ProjectCache::try_lease(directory.clone(), &identity, false)?;
        let active = idle.is_none();
        let lease = match idle {
            Some(lease) => lease,
            None => match ProjectCache::try_lease(directory.clone(), &identity, true)? {
                Some(lease) => lease,
                None => return Ok(None), // An exclusive cleanup owns this marker.
            },
        };
        let state = inspection::inspect(&directory, inspection::Layout::Project, cancel, budget)?;
        if !state.populated && state.safe {
            return Ok(None);
        }
        Ok(Some(Self {
            root,
            directory,
            owner: Owner::Local(identity),
            state,
            last_used: lease.last_used,
            active,
        }))
    }
}

// The automatic pass has a fixed project limit. A larger explicit scan
// keeps full ordering without accumulating unbounded paths in memory.
const IN_MEMORY: usize = 64;
const PATH_BUDGET: usize = 256 * 1024;

pub(crate) struct Catalog {
    pub stop_reason: Option<&'static str>,
    pub size_complete: bool,
    pub total_bytes: u64,
    pub count: u64,
    pending: Vec<Record>,
    paths: usize,
    spill: Option<spill::Ordered>,
}

impl Catalog {
    fn empty() -> Self {
        Self {
            stop_reason: None,
            size_complete: true,
            total_bytes: 0,
            count: 0,
            pending: Vec::new(),
            paths: 0,
            spill: None,
        }
    }

    fn push(&mut self, record: Record) -> Result<()> {
        self.size_complete &= record.state.bytes_complete;
        self.total_bytes = self
            .total_bytes
            .checked_add(record.state.bytes)
            .ok_or_else(|| Error::operation("cache byte count overflow"))?;
        self.count += 1;
        self.paths = self
            .paths
            .saturating_add(record.root.capacity() + record.directory.capacity());
        if self.spill.is_none() && (self.pending.len() >= IN_MEMORY || self.paths > PATH_BUDGET) {
            let db = spill::Ordered::new()?;
            for row in self.pending.drain(..) {
                db.insert(row)?;
            }
            self.spill = Some(db);
        }
        match &self.spill {
            Some(db) => db.insert(record),
            None => {
                self.pending.push(record);
                Ok(())
            }
        }
    }

    pub(crate) fn project(
        store: &CacheStore,
        root: &Path,
        identity: &str,
        cancel: &Cancellation,
    ) -> Result<Self> {
        let mut catalog = Self::empty();
        if let Some(row) = Record::local(root.to_owned(), identity.to_owned(), cancel, None)? {
            catalog.push(row)?;
        }
        match legacy::for_root(store, root, cancel) {
            Ok(Some(row)) => catalog.push(row)?,
            Ok(None) => {}
            Err(_) => {
                cancel.check()?;
                catalog.size_complete = false;
                catalog.stop_reason = Some("protected_cache");
            }
        }
        Ok(catalog)
    }

    pub(crate) fn scan(
        store: &CacheStore,
        current: Option<(&Path, &str)>,
        cancel: &Cancellation,
        mut budget: Option<&mut ScanBudget>,
    ) -> Result<Self> {
        let mut catalog = Self::empty();
        if let Some((root, id)) = current
            && let Some(row) = Record::local(root.to_owned(), id.to_owned(), cancel, None)?
        {
            catalog.push(row)?;
        }
        let mut projects = 0;
        let auto = budget.is_some();
        let start = budget.as_ref().and_then(|b| b.resume_after);
        let result = registry::visit_projects(store, auto, start, cancel, |root, identity| {
            if budget
                .as_deref_mut()
                .is_some_and(|b| !b.advance() || projects >= IN_MEMORY)
            {
                catalog.stop_reason = Some("maintenance_scan_limit");
                return Ok(false);
            }
            projects += 1;
            if current.is_some_and(|(p, _)| root == p)
                || !project::matches_root(store, &root, &identity)
            {
                return Ok(true);
            }
            match Record::local(root, identity, cancel, budget.as_deref_mut()) {
                Ok(Some(row)) if row.state.reason == Some("scan_limit") => {
                    catalog.stop_reason = Some("maintenance_scan_limit");
                    return Ok(false);
                }
                Ok(Some(row)) => catalog.push(row)?,
                Ok(None) => {}
                Err(_) => {
                    cancel.check()?;
                    catalog.stop_reason = Some("protected_cache");
                }
            }
            Ok(true)
        });
        let next = result?;
        if let Some(budget) = budget {
            budget.resume_after = next;
            // Even the final page of a resumed sweep is only a subset.
            // Capacity eviction requires a complete, globally ordered catalog.
            if start.is_some() {
                catalog
                    .stop_reason
                    .get_or_insert("maintenance_partial_sweep");
            }
        }
        if !auto {
            legacy::visit(store, cancel, |row| match row {
                Ok(row) => catalog.push(row),
                Err(_) => {
                    cancel.check()?;
                    catalog.stop_reason = Some("protected_cache");
                    Ok(())
                }
            })?;
        }
        catalog.size_complete &= catalog.stop_reason.is_none();
        Ok(catalog)
    }

    pub(crate) fn visit(&mut self, mut consume: impl FnMut(Record) -> Result<()>) -> Result<()> {
        if let Some(db) = self.spill.take() {
            return db.visit(consume);
        }
        self.pending
            .sort_unstable_by(|a, b| (a.last_used, &a.directory).cmp(&(b.last_used, &b.directory)));
        for record in self.pending.drain(..) {
            consume(record)?;
        }
        Ok(())
    }
}

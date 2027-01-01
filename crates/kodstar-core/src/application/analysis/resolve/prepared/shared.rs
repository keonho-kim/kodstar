// Purpose: 읽기 작업자와 공유할 세대별 불변 인덱스의 준비와 예산을 관리한다.
// Pattern: Immutable Snapshot.
// Usage: 쓰기 연결에서 준비하며 각 작업자는 같은 불변 배열을 참조한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/prepared.rs, crates/kodstar-core/src/application/analysis/resolve/facts/parallel.rs.

use super::Prepared;
use crate::domain::diagnostics::Result;
use rusqlite::Connection;

impl Prepared<'_> {
    pub(in crate::application::analysis::resolve) fn prepare_csharp(
        &mut self,
        c: &Connection,
        cancel: &crate::Cancellation,
    ) -> Result<()> {
        let limit = (self.budget.remaining() / 4).min(4 << 20);
        let mut budget = super::super::budget::Budget {
            remaining: limit,
            cancel,
        };
        if let Some(index) = super::super::namespaces::csharp::Index::load(c, &mut budget)? {
            self.budget.reserve(limit - budget.remaining)?;
            self.csharp = Some(std::sync::Arc::new(index));
        }
        Ok(())
    }

    pub(in crate::application::analysis::resolve) fn prepare_quality(
        &mut self,
        c: &crate::infrastructure::index::cached::Sql<'_>,
        cancel: &crate::Cancellation,
    ) -> Result<()> {
        let limit = (self.budget.remaining() / 4).min(1 << 20);
        let mut budget = super::super::budget::Budget {
            remaining: limit,
            cancel,
        };
        self.quality = super::super::source_quality::Quality::load(c, &mut budget)?;
        if matches!(
            self.quality,
            super::super::source_quality::Quality::Indexed(_)
        ) {
            self.budget.reserve(limit - budget.remaining)?;
        }
        Ok(())
    }

    pub(in crate::application::analysis::resolve) fn prepare_directives(
        &mut self,
        c: &Connection,
        cancel: &crate::Cancellation,
    ) -> Result<()> {
        let limit = (self.budget.remaining() / 4).min(4 << 20);
        if let Some(index) = super::super::cxx::macros::directives::Index::load(c, limit, cancel)? {
            self.budget.reserve(index.bytes)?;
            self.directives = Some(std::sync::Arc::new(index));
        }
        Ok(())
    }

    pub(in crate::application::analysis::resolve) fn prepare_headers(
        &mut self,
        c: &Connection,
        cancel: &crate::Cancellation,
    ) -> Result<()> {
        let limit = (self.budget.remaining() / 4).min(4 << 20);
        if let Some(headers) = super::super::cxx::providers::Index::load(c, limit, cancel)? {
            self.budget.reserve(headers.bytes)?;
            self.headers = Some(std::sync::Arc::new(headers));
        }
        Ok(())
    }

    // Only the writer accounts for the immutable columns shared by all readers.
    pub(in crate::application::analysis::resolve) fn share_declarations(
        &mut self,
        c: &Connection,
        cancel: &crate::Cancellation,
    ) -> Result<()> {
        let limit = (self.budget.remaining() / 2).min(16 << 20);
        if let Some(catalog) = super::super::catalog::Catalog::load(c, limit, cancel)? {
            self.budget.reserve(catalog.bytes)?;
            tracing::info!(declaration_bytes = catalog.bytes, "shared lookup index");
            self.catalog = Some(std::sync::Arc::new(catalog));
        }
        Ok(())
    }

    pub(in crate::application::analysis::resolve) fn start_range(
        &mut self,
        cancel: &crate::Cancellation,
    ) -> Result<()> {
        self.journal.get_mut().start_runs(&self.budget, cancel)
    }
}

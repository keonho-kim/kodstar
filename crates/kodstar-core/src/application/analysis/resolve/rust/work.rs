// Purpose: 한 구문의 후보·분기·조회 근거를 한도 안에 보관하고 확정 후 저널에 전달.
// Pattern: Transactional Working Set.
// Usage: facts가 Rust 선언 집합을 빌려 열고 한도 초과 시 미확정 값만 폐기한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/facts.rs, crates/kodstar-core/src/application/analysis/resolve/publication.rs.

use super::{super::prepared::Prepared, index::Index};
use crate::domain::diagnostics::{Error, Result};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::cell::{Cell, RefCell};

pub(in super::super) const SCRATCH: usize = 256 * 1024;

#[derive(Debug)]
struct UseSql;

impl std::fmt::Display for UseSql {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("lookup needs disk staging")
    }
}
impl std::error::Error for UseSql {}

// Only this private signal may restart an uncommitted lookup. In particular,
// cancellation and I/O errors must propagate to the owning transaction.
pub(in super::super) fn fallback() -> Error {
    Error::caused_by("in-memory lookup limit", UseSql)
}
pub(in super::super) fn deferred(e: &Error) -> bool {
    std::error::Error::source(e).is_some_and(|s| s.is::<UseSql>())
}

type Evidence = (SmolStr, SmolStr, bool);

pub(in super::super) struct Work<'a> {
    pub catalog: &'a Index,
    pub ids: Vec<i64>,
    pub saved: Vec<(usize, Vec<i64>)>,
    pub external: Vec<(usize, String)>,
    evidence: RefCell<SmallVec<[Evidence; 4]>>,
    remaining: Cell<usize>,
}

impl<'a> Work<'a> {
    pub fn new(catalog: &'a Index) -> Self {
        Self {
            catalog,
            ids: Vec::new(),
            saved: Vec::new(),
            external: Vec::new(),
            evidence: RefCell::default(),
            remaining: Cell::new(SCRATCH / 2),
        }
    }
    // Charge all growth for a fact, including nested scratch, without reclaiming
    // it until the fact finishes. Leave half the reservation for Vec rounding.
    pub fn charge(&self, bytes: usize) -> Result<()> {
        self.remaining.set(
            self.remaining
                .get()
                .checked_sub(bytes)
                .ok_or_else(fallback)?,
        );
        Ok(())
    }
    pub fn add(&mut self, id: i64) -> Result<()> {
        if let Err(at) = self.ids.binary_search(&id) {
            self.charge(size_of::<i64>())?;
            self.ids.insert(at, id);
        }
        Ok(())
    }
    pub fn record(&self, kind: &str, key: &str, found: bool) -> Result<()> {
        self.charge(size_of::<Evidence>() + kind.len() + key.len())?;
        self.evidence
            .borrow_mut()
            .push((kind.into(), key.into(), found));
        Ok(())
    }
    pub fn commit(
        &self,
        prepared: &Prepared<'_>,
        file: i64,
        fact: i64,
        expression: &str,
        found: bool,
    ) -> Result<()> {
        self.charge(size_of::<Evidence>() + "expression".len() + expression.len())?;
        let mut journal = prepared.journal.borrow_mut();
        for (kind, key, found) in self.evidence.borrow().iter() {
            journal.record(file, fact, kind, key, *found)?;
        }
        journal.record(file, fact, "expression", expression, found)
    }
    pub fn restrict(&mut self, mut f: impl FnMut(i64) -> Result<bool>) -> Result<()> {
        let mut keep = 0;
        for i in 0..self.ids.len() {
            let id = self.ids[i];
            if f(id)? {
                self.ids[keep] = id;
                keep += 1;
            }
        }
        self.ids.truncate(keep);
        Ok(())
    }
}

// Purpose: 병렬 추출로 같은 파일의 사실이 교차할 때 범위 색인을 재사용한다.
// Pattern: Bounded working set.
// Usage: 한 관계 스캔 안에서만 유지하며 작업자·단계·세대 사이에 공유하지 않는다.
// Related: crates/kodstar-core/src/application/analysis/resolve/scopes.rs, crates/kodstar-core/src/application/analysis/resolve/facts/scan.rs.

use super::{Atoms, Lexical};
use crate::domain::{diagnostics::Result, languages::Language};
use crate::infrastructure::index::cached::Sql;
use smallvec::SmallVec;

#[derive(Default)]
pub(in crate::application::analysis::resolve) struct RecentFiles {
    // The first visit to a file does not justify retaining it.
    seen: [Option<i64>; 8],
    returning: bool,
    parked: SmallVec<[Lexical; 3]>,
}

impl Lexical {
    fn allocated(&self) -> usize {
        self.text.capacity()
            + self.entries.capacity() * size_of::<super::Entry>()
            + self.records.capacity() * size_of::<super::Record>()
            + self.parents.capacity() * size_of::<super::Scope>()
            + self.symbols.capacity() * size_of::<super::Symbol>()
            + self.imports.capacity() * size_of::<u32>()
    }
}

impl RecentFiles {
    pub(in crate::application::analysis::resolve) fn enter(
        &mut self,
        active: &mut Lexical,
        c: &Sql<'_>,
        file: i64,
        language: Language,
        limit: usize,
        atoms: Option<&Atoms>,
    ) -> Result<()> {
        let native = matches!(language, Language::C | Language::Cpp);
        if !native && !matches!(language, Language::Python | Language::CSharp) {
            self.parked.clear();
            self.returning = false;
            return active.load(c, file, limit, atoms, false);
        }
        let hit = self
            .parked
            .iter()
            .position(|s| s.file == Some(file))
            .map(|at| self.parked.remove(at));
        let old = std::mem::take(active);
        if self.returning && old.complete {
            if self.parked.len() == self.parked.inline_size() {
                self.parked.remove(0);
            }
            self.parked.push(old);
        } else {
            drop(old);
        }
        self.returning = hit.is_some() || self.seen.contains(&Some(file));
        self.seen.rotate_right(1);
        self.seen[0] = Some(file);
        if let Some(snapshot) = hit {
            *active = snapshot;
            return Ok(());
        }
        // The active file and all parked allocations share the original
        // worker budget. Evict before retrying a large or sparse table.
        let used = self.parked.iter().map(Lexical::allocated).sum::<usize>();
        active.load(c, file, limit.saturating_sub(used), atoms, native)?;
        if !active.complete && used > 0 {
            self.parked.clear();
            active.load(c, file, limit, atoms, native)?;
        }
        Ok(())
    }
}

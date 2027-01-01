// Purpose: 제한된 구문 ID 범위의 언어별 스코프 선택과 순차 관계 판정.
// Pattern: Ordered Range Scan.
// Usage: 단일 쓰기 연결과 각 독립 작업자가 같은 해석 규칙을 실행한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/facts.rs, crates/kodstar-core/src/application/analysis/resolve/facts/parallel.rs.

use super::{
    Cancellation, Connection, FileContext, Phase, Prepared, Progress, Result, context, read_batch,
};

#[derive(Clone, Copy)]
pub(super) struct Scan {
    pub phase: Phase,
    pub full: bool,
    pub merged: bool,
    pub after: i64,
    pub end: i64,
}

impl Scan {
    pub(super) fn run<'conn>(
        self,
        c: &Connection<'conn>,
        prepared: &mut Prepared<'conn>,
        cancel: &Cancellation,
        mut processed: u64,
        progress: &mut dyn FnMut(&Progress) -> Result<()>,
    ) -> Result<u64> {
        let budget = (c.limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH)? as usize / 16)
            .clamp(1024, 65536);
        let mut current: Option<FileContext> = None;
        let mut recent = super::super::scopes::recent::RecentFiles::default();
        let mut after = self.after;
        let atoms = prepared.catalog.as_deref().map(|catalog| &catalog.atoms);
        let mut facts = c.cached_prepare(&self.phase.query(self.full, atoms.is_some()))?;
        loop {
            cancel.check()?;
            let batch = read_batch(&mut facts, after, self.end, budget, atoms)?;
            if batch.is_empty() {
                break;
            }
            for item in batch {
                cancel.check()?;
                processed += 1;
                after = item.fact;
                if item.documentation() {
                    continue;
                }
                if current
                    .as_ref()
                    .is_none_or(|f| f.id != item.file || f.language != item.language)
                {
                    current = context(c, item.file, Some(item.language))?;
                    recent.enter(
                        prepared.lexical.get_mut(),
                        c,
                        item.file,
                        item.language,
                        prepared.lexical_limit,
                        atoms,
                    )?;
                }
                if let Some(file) = &current {
                    if self.phase == Phase::Remaining
                        && !self.merged
                        && !prepared.quality.partial()
                        && item.local(c, prepared, file)?
                    {
                        continue;
                    }
                    item.resolve(c, prepared, file, self.phase, self.merged, false)?;
                }
            }
            prepared.journal.get_mut().flush()?;
            if let Some(file) = &current {
                progress(&Progress::task(
                    "resolve",
                    file.path.to_string_lossy().into_owned(),
                    Some(format!("{processed} facts checked")),
                ))?;
            }
        }
        Ok(processed)
    }
}

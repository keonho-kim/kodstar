// Purpose: 해석 종료 시 SQL 원문과 바인딩을 노출하지 않고 실행 비용 집계.
// Pattern: Operation Metrics.
// Usage: resolve가 고정 statement와 반환된 풀의 현재 표본을 한 번 기록.
// Related: crates/kodstar-core/src/application/analysis/resolve/prepared.rs, crates/kodstar-core/src/infrastructure/index/cached.rs.

use super::Prepared;
use crate::infrastructure::index::cached::Sql;
use rusqlite::{Statement, StatementStatus};

#[derive(Default)]
struct Counters {
    runs: i64,
    steps: i64,
    scans: i64,
    sorts: i64,
    autoindex: i64,
    replans: i64,
    bytes: i64,
}
impl Counters {
    fn record(&mut self, q: &Statement<'_>) {
        let count = |s| i64::from(q.get_status(s));
        self.runs += count(StatementStatus::Run);
        self.steps += count(StatementStatus::VmStep);
        self.scans += count(StatementStatus::FullscanStep);
        self.sorts += count(StatementStatus::Sort);
        self.autoindex += count(StatementStatus::AutoIndex);
        self.replans += count(StatementStatus::RePrepare);
        self.bytes += count(StatementStatus::MemUsed);
    }
    fn report(&self, group: &str) {
        tracing::info!(
            group,
            runs = self.runs,
            vm_steps = self.steps,
            fullscan_steps = self.scans,
            sorts = self.sorts,
            autoindex_rows = self.autoindex,
            reprepares = self.replans,
            statement_bytes = self.bytes,
            "resolution statement sample"
        );
    }
}
impl Prepared<'_> {
    pub(super) fn report(&self, pool: &Sql<'_>) {
        if !tracing::enabled!(tracing::Level::INFO) {
            return;
        }
        let mut fixed = Counters::default();
        for query in [
            &self.binding,
            &self.binding_exact,
            &self.candidates,
            &self.rust,
            &self.counts,
            &self.internal_ids,
            &self.clear_candidates,
            &self.clear_externals,
        ] {
            fixed.record(&query.borrow());
        }
        for plans in [&self.staged, &self.immediate] {
            for plan in [&plans.internal, &plans.external, &plans.unresolved] {
                fixed.record(&plan.borrow());
            }
        }
        fixed.report("fixed");
        let mut retained = Counters::default();
        pool.visit_idle(|q| retained.record(q));
        retained.report("retained");
        let journal = self.journal.borrow();
        tracing::info!(
            dependency_rows = journal.rows,
            dependency_statements = journal.statements,
            dependency_steps = journal.steps,
            binding_steps = self.binding.borrow().get_status(StatementStatus::VmStep),
            exact_binding_steps = self
                .binding_exact
                .borrow()
                .get_status(StatementStatus::VmStep),
            candidate_steps = self.candidates.borrow().get_status(StatementStatus::VmStep),
            "resolution SQL work"
        );
    }
}

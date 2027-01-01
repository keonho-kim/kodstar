// Purpose: 조회 성공·실패 기록의 메모리 보관, SQLite 전환 및 저장 순서 관리.
// Pattern: Bounded Write Batch.
// Usage: resolve가 한 해석 세대 동안 기록하고 실제 조회에 앞서 필요한 근거만 SQL에 반영.
// Related: crates/kodstar-core/src/infrastructure/index/dependencies/initial.rs, crates/kodstar-core/src/infrastructure/index/dependencies/publication.rs.

use super::initial::{Initial, Ordered};
use super::runs::Runs;
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use crate::infrastructure::index::fixed::Budget;
use rusqlite::{Connection, params};

const BATCH_ROWS: usize = 32;
static BATCH: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let rows = ["(?,?,?,?)"; BATCH_ROWS].join(",");
    format!(
        "WITH batch(fact_id,kind,lookup_key,found) AS (VALUES {rows})
        INSERT OR REPLACE INTO resolution_dependencies
        SELECT fact_id,kind,lookup_key,found FROM batch WHERE fact_id IS NOT NULL"
    )
});
const SINGLE: &str = "INSERT OR REPLACE INTO resolution_dependencies VALUES(?1,?2,?3,?4)";

struct Row {
    fact: i64,
    kind: smol_str::SmolStr,
    key: String,
    found: bool,
}

pub(crate) struct Journal<'conn> {
    connection: &'conn Connection,
    initial: Option<Initial>,
    can_stream: bool,
    runs: Option<Runs>,
    pending: Vec<Row>,
    bytes: usize,
    pub(crate) limit: usize,
    pub(crate) rows: u64,
    pub(crate) statements: u64,
    pub(crate) steps: u64,
}

impl<'conn> Journal<'conn> {
    pub(crate) fn new(connection: &'conn Connection, limit: usize) -> Self {
        Self {
            connection,
            initial: None,
            can_stream: false,
            runs: None,
            pending: Vec::new(),
            bytes: 0,
            limit: (limit / 64).min(32768),
            rows: 0,
            statements: 0,
            steps: 0,
        }
    }

    pub(crate) fn buffer_initial(
        &mut self,
        budget: &Budget<'_>,
        cancel: &Cancellation,
    ) -> Result<()> {
        let available = budget.remaining();
        let ceiling = (available * 2 / 3).min(16 << 20);
        let can_stream = budget.limit >= Runs::MIN_LIMIT && ceiling >= Runs::BUDGET;
        // A streamable journal needs one run and its writer. Let it roll
        // over early instead of filling the space needed for live edges.
        // Without temporary runs, retain extra headroom before SQL replay.
        let reserved = if can_stream {
            (available / 3).clamp(Runs::BUDGET, ceiling)
        } else {
            ceiling
        };
        let overhead = if can_stream { Runs::OVERHEAD } else { 0 };
        if let Some(initial) = Initial::new(self.connection, reserved - overhead, cancel)? {
            budget.reserve(reserved)?;
            self.can_stream = can_stream;
            self.initial = Some(initial);
        } else if budget.remaining() >= Runs::BUDGET && Runs::eligible(self.connection)? {
            self.start_runs(budget, cancel)?;
        }
        Ok(())
    }

    pub(crate) fn start_runs(&mut self, budget: &Budget<'_>, cancel: &Cancellation) -> Result<()> {
        if budget.remaining() >= Runs::BUDGET
            && let Some(batch) = Runs::new(cancel)
        {
            budget.reserve(Runs::BUDGET)?;
            self.runs = Some(batch);
        }
        Ok(())
    }

    pub(crate) fn split(&mut self) -> Result<bool> {
        if self.can_stream && self.initial.is_some() {
            self.runs = Runs::adopt(&mut self.initial);
        }
        if self.runs.is_some() {
            return Ok(true);
        }
        self.prepare_read()?;
        Ok(false)
    }

    pub(crate) fn into_ranges(mut self) -> Result<Option<Runs>> {
        self.flush()?;
        if let Some(runs) = self.runs.as_mut() {
            runs.seal()?;
        }
        Ok(self.runs)
    }

    pub(crate) fn append(&mut self, part: Option<Runs>) -> Result<()> {
        if let Some(mut batch) = part {
            if let Some(runs) = self.runs.as_mut() {
                runs.seal()?;
                if runs.append(&mut batch) {
                    return Ok(());
                }
            }
            self.spill()?;
            batch.replay(|fact, kind, key, found| self.write(fact, kind, key, found))?;
            return self.flush();
        }
        self.prepare_read()
    }

    pub(crate) fn record(
        &mut self,
        file: i64,
        fact: i64,
        kind: &str,
        key: &str,
        found: bool,
    ) -> Result<()> {
        if let Some(batch) = &mut self.initial {
            if batch.push(file, fact, kind, key, found) {
                return Ok(());
            }
            if self.can_stream {
                self.runs = Runs::adopt(&mut self.initial);
            }
        }
        if let Some(runs) = &mut self.runs
            && runs.push(file, fact, kind, key, found)?
        {
            return Ok(());
        }
        // Any unsupported observation must follow all previously recorded
        // rows, including the last replacement for the same fact/key.
        if self.initial.is_some() || self.runs.is_some() {
            self.spill()?;
        }
        self.write(fact, kind, key, found)
    }

    fn write(&mut self, fact: i64, kind: &str, key: &str, found: bool) -> Result<()> {
        if let Some(row) = self
            .pending
            .iter_mut()
            .find(|row| row.fact == fact && row.kind == kind && row.key == key)
        {
            row.found = found;
            return Ok(());
        }
        let overhead = BATCH_ROWS * std::mem::size_of::<Row>();
        let bytes = key.len().saturating_add(kind.len());
        if bytes.saturating_add(overhead) > self.limit {
            self.flush()?;
            let mut statement = self.connection.prepare_cached(SINGLE)?;
            let before = statement.get_status(rusqlite::StatementStatus::VmStep);
            statement.execute(params![fact, kind, key, found])?;
            self.steps += (statement.get_status(rusqlite::StatementStatus::VmStep) - before) as u64;
            self.rows += 1;
            self.statements += 1;
            return Ok(());
        }
        if self.pending.len() == BATCH_ROWS || self.bytes + bytes + overhead > self.limit {
            self.flush()?;
        }
        self.pending.push(Row {
            fact,
            kind: kind.into(),
            key: key.to_owned(),
            found,
        });
        self.bytes += bytes;
        Ok(())
    }

    fn spill(&mut self) -> Result<()> {
        if let Some(batch) = self.runs.take() {
            batch.replay(|fact, kind, key, found| self.write(fact, kind, key, found))?;
        }
        if let Some(batch) = self.initial.take() {
            batch.replay(|fact, kind, key, found| self.write(fact, kind, key, found))?;
        }
        Ok(())
    }

    // SQL readers must observe this lookup's pending rows.
    pub(crate) fn prepare_read(&mut self) -> Result<()> {
        self.spill()?;
        self.flush()
    }

    // Only owned evidence crosses the thread boundary. The writer retains
    // the connection and joins the sorter before publishing or rolling back.
    pub(crate) fn publish<T>(
        mut self,
        parallel: bool,
        edges: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if let Some(mut runs) = self.runs.take() {
            let _span = tracing::info_span!("publish_dependencies").entered();
            if runs.publish(self.connection)? {
                drop(runs);
                drop(_span);
                return edges();
            }
            runs.replay(|fact, kind, key, found| self.write(fact, kind, key, found))?;
        }
        self.flush()?;
        let Some(batch) = self.initial.take() else {
            self.finish(None)?;
            return edges();
        };
        if !parallel || !batch.worth_parallel() {
            self.finish(Some(batch.order()?))?;
            return edges();
        }
        let (ordered, result) = std::thread::scope(|scope| -> Result<_> {
            let sorter = std::thread::Builder::new()
                .name("kodstar-evidence".into())
                .spawn_scoped(scope, move || batch.order())
                .map_err(|e| Error::caused_by("start lookup evidence sorter", e))?;
            let result = edges();
            let ordered = sorter
                .join()
                .map_err(|_| Error::operation("lookup evidence sorter panicked"))?;
            Ok((ordered?, result?))
        })?;
        self.finish(Some(ordered))?;
        Ok(result)
    }

    fn finish(&self, ordered: Option<Ordered>) -> Result<()> {
        let _span = tracing::info_span!("publish_dependencies").entered();
        super::publication::publish(self.connection, ordered)?;
        self.connection
            .execute("DELETE FROM resolution_dependencies", [])?;
        Ok(())
    }

    pub(crate) fn flush(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let mut statement = self.connection.prepare_cached(&BATCH)?;
        let before = statement.get_status(rusqlite::StatementStatus::VmStep);
        // Unused tuples have a NULL fact ID, including after a full batch.
        statement.clear_bindings();
        for (i, row) in self.pending.iter().enumerate() {
            let base = i * 4;
            statement.raw_bind_parameter(base + 1, row.fact)?;
            statement.raw_bind_parameter(base + 2, row.kind.as_str())?;
            statement.raw_bind_parameter(base + 3, &row.key)?;
            statement.raw_bind_parameter(base + 4, row.found)?;
        }
        statement.raw_execute()?;
        self.steps += (statement.get_status(rusqlite::StatementStatus::VmStep) - before) as u64;
        self.rows += self.pending.len() as u64;
        self.statements += 1;
        self.pending.clear();
        self.bytes = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests;

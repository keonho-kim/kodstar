// Purpose: 조회 성공·실패 기록의 메모리 보관, SQLite 전환 및 저장 순서 관리.
// Pattern: Bounded Write Batch.
// Usage: resolve가 한 해석 세대 동안 기록하고 실제 조회에 앞서 필요한 근거만 SQL에 반영.
// Related: crates/kodstar-core/src/infrastructure/index/dependencies/initial.rs, crates/kodstar-core/src/infrastructure/index/dependencies/publication.rs.

use super::initial::{Initial, Ordered};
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
        let limit = (budget.remaining() * 2 / 3).min(16 << 20);
        if let Some(initial) = Initial::new(self.connection, limit, cancel)? {
            budget.reserve(limit)?;
            self.initial = Some(initial);
        }
        Ok(())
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
            // Replay before the triggering row so replacements preserve their order.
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
        if let Some(batch) = self.initial.take() {
            batch.replay(|fact, kind, key, found| self.write(fact, kind, key, found))?;
        }
        Ok(())
    }

    // SQL readers such as Python getattr must observe this lookup's pending rows.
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
mod tests {
    use super::*;

    #[test]
    fn a_short_batch_does_not_replay_previous_slots() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(
            "CREATE TABLE resolution_dependencies(fact_id,kind,lookup_key,found,
            PRIMARY KEY(fact_id,kind,lookup_key)) WITHOUT ROWID;",
        )?;
        let mut journal = Journal::new(&c, 1024 * 1024);
        for fact in 1..=32 {
            journal.record(1, fact, "scope:type", "Item", false)?;
        }
        journal.flush()?;
        c.execute("DELETE FROM resolution_dependencies", [])?;
        journal.record(1, 33, "module_provider", "crate::api", true)?;
        journal.flush()?;
        assert_eq!(
            c.query_row("SELECT count(*) FROM resolution_dependencies", [], |r| r
                .get::<_, i64>(0))?,
            1
        );
        Ok(())
    }

    #[test]
    fn final_dependencies_preserve_replacement_order_and_rollback() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch("CREATE TABLE resolution_dependencies(fact_id INTEGER CHECK(fact_id>0),kind TEXT,lookup_key TEXT,found INTEGER,PRIMARY KEY(fact_id,kind,lookup_key));BEGIN;")?;
        let mut journal = Journal::new(&c, 1024 * 1024);
        journal.record(1, 1, "expression", "key", true)?;
        journal.record(1, 2, "expression", "missing", false)?;
        journal.record(1, 1, "expression", "key", false)?;
        journal.record(1, 1, "scope:value", "key", true)?;
        journal.flush()?;
        let found:bool=c.query_row("SELECT found FROM resolution_dependencies WHERE fact_id=1 AND kind='scope:value' AND lookup_key='key'",[],|r|r.get(0))?;
        assert!(found);
        let count: i64 = c.query_row(
            "SELECT count(*) FROM resolution_dependencies WHERE found=0",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(count, 2);
        journal.record(1, 3, "expression", "valid", true)?;
        journal.record(1, -1, "expression", "invalid", true)?;
        assert!(journal.flush().is_err());
        assert_eq!(
            c.query_row("SELECT count(*) FROM resolution_dependencies", [], |r| r
                .get::<_, i64>(0))?,
            3
        );
        c.execute_batch("ROLLBACK")?;
        assert_eq!(
            c.query_row("SELECT count(*) FROM resolution_dependencies", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        Ok(())
    }

    #[test]
    fn oversized_evidence_preserves_prior_misses_and_later_replacements() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(
            "BEGIN;
            CREATE TABLE resolution_dependencies(fact_id,kind,lookup_key,found,
               PRIMARY KEY(fact_id,kind,lookup_key)) WITHOUT ROWID;
            CREATE TABLE dictionary_blocks(id);
            CREATE TABLE dictionary_routes(id);
            CREATE TABLE lookup_pages(id);
            CREATE TABLE atoms(id,value);
            CREATE TABLE facts_rows(language);",
        )?;
        let mut journal = Journal::new(&c, 1 << 20);
        journal.initial = Initial::new(&c, 1 << 20, &crate::Cancellation::default())?;
        journal.record(1, 1, "scope", "a", false)?;
        journal.record(1, 1, "scope", "b", true)?;
        journal.record(1, 1, "scope", &"x".repeat(65536), true)?;
        journal.record(1, 1, "scope", "b", false)?;
        journal.flush()?;
        let summary = c.query_row(
            "SELECT count(*), sum(found),max(length(lookup_key)) FROM resolution_dependencies",
            [],
            |r| {
                Ok((
                    r.get::<_, u32>(0)?,
                    r.get::<_, u32>(1)?,
                    r.get::<_, u32>(2)?,
                ))
            },
        )?;
        assert_eq!(summary, (3, 1, 65536));
        Ok(())
    }
}

// Purpose: 한 작업의 고정 SQLite 문장과 함께 보유한 데이터의 메모리 한도 관리.
// Pattern: Resource Budget.
// Usage: 구문 저장과 관계 해석이 각각 별도의 Budget에서 고정 SQL을 준비한다.
// Related: crates/kodstar-core/src/infrastructure/index/fact_statements.rs, crates/kodstar-core/src/application/analysis/resolve/prepared.rs.

use crate::domain::diagnostics::{Error, ErrorKind, Result};
use rusqlite::{Connection, Params, Statement, StatementStatus};
use std::cell::{Cell, Ref, RefCell};
use std::rc::Rc;

/// Each plan returns its own memory on drop. The operation retains reservations
/// for its other data, including the lexical cache, until it finishes.
pub(crate) struct Budget<'conn> {
    connection: &'conn Connection,
    used: Cell<usize>,
    pub(crate) limit: usize,
    message: &'static str,
}

impl<'conn> Budget<'conn> {
    pub(crate) fn new(connection: &'conn Connection, message: &'static str) -> Result<Rc<Self>> {
        Ok(Rc::new(Self {
            connection,
            used: Cell::new(0),
            limit: connection.limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH)? as usize,
            message,
        }))
    }

    pub(crate) fn remaining(&self) -> usize {
        self.limit.saturating_sub(self.used.get())
    }

    pub(crate) fn reserve(&self, bytes: usize) -> Result<()> {
        if bytes > self.remaining() {
            return Err(Error::new(ErrorKind::Limit, self.message));
        }
        self.used.set(self.used.get() + bytes);
        Ok(())
    }

    pub(crate) fn prepare(self: &Rc<Self>, sql: &str) -> Result<Plan<'conn>> {
        let statement = self.connection.prepare(sql)?;
        let bytes = statement.get_status(StatementStatus::MemUsed) as usize;
        self.reserve(bytes)?;
        Ok(Plan {
            budget: Rc::clone(self),
            statement: RefCell::new(statement),
            bytes: Cell::new(bytes),
            measured: Cell::new(false),
        })
    }
}

pub(crate) struct Plan<'conn> {
    budget: Rc<Budget<'conn>>,
    statement: RefCell<Statement<'conn>>,
    bytes: Cell<usize>,
    measured: Cell<bool>,
}

impl<'conn> Plan<'conn> {
    pub(crate) fn borrow(&self) -> Ref<'_, Statement<'conn>> {
        self.statement.borrow()
    }

    // The owner bounds retained rows and their payloads until execution.
    pub(super) fn bind_row(
        &mut self,
        offset: usize,
        values: &[&dyn rusqlite::ToSql],
    ) -> Result<()> {
        let statement = self.statement.get_mut();
        for (i, value) in values.iter().enumerate() {
            statement.raw_bind_parameter(offset + i + 1, *value)?;
        }
        Ok(())
    }

    pub(crate) fn run<T>(
        &self,
        operation: impl FnOnce(&mut Statement<'conn>) -> rusqlite::Result<T>,
    ) -> Result<T> {
        let mut statement = self
            .statement
            .try_borrow_mut()
            .map_err(|_| Error::operation("prepared query is already active"))?;
        let result = operation(&mut statement);
        // A failed step can also recompile. Account for that change and release
        // the bound values even when propagating the original SQLite error.
        statement.clear_bindings();
        // Fixed plans retain no bound values. SQLite walks all VM instructions
        // for MEMUSED. Charge a new VM after first execution or recompilation.
        if statement.reset_status(StatementStatus::RePrepare) == 0
            && self.measured.replace(true)
            && result.is_ok()
        {
            return Ok(result?);
        }
        let bytes = statement.get_status(StatementStatus::MemUsed) as usize;
        let prior = self.bytes.replace(bytes);
        let total = self
            .budget
            .used
            .get()
            .saturating_sub(prior)
            .saturating_add(bytes);
        self.budget.used.set(total);
        let value = result?;
        if total > self.budget.limit {
            return Err(Error::new(ErrorKind::Limit, self.budget.message));
        }
        Ok(value)
    }

    pub(crate) fn execute(&self, params: impl Params) -> Result<()> {
        self.run(|s| s.execute(params).map(|_| ()))
    }

    pub(super) fn integer(&self, params: impl Params) -> Result<i64> {
        self.run(|s| s.query_row(params, |r| r.get(0)))
    }
}

impl Drop for Plan<'_> {
    fn drop(&mut self) {
        self.budget
            .used
            .set(self.budget.used.get() - self.bytes.get());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::named_params;

    #[test]
    fn a_failed_insert_cannot_leak_bindings_into_the_next_row() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch("CREATE TABLE items(id INTEGER CHECK(id > 0), extra TEXT)")?;
        let budget = Budget::new(&c, "statement limit")?;
        let insert = budget.prepare("INSERT INTO items VALUES(:id,:extra)")?;
        assert!(
            insert
                .execute(named_params! {":id": -1, ":extra": "stale"})
                .is_err()
        );
        insert.execute(named_params! {":id": 1})?;
        let row = c.query_row("SELECT id,extra FROM items", [], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
        })?;
        assert_eq!(row, (1, None));
        Ok(())
    }

    #[test]
    fn releasing_a_plan_frees_its_share_of_the_operation_budget() -> Result<()> {
        let c = Connection::open_in_memory()?;
        let budget = Budget::new(&c, "statement limit")?;
        let plan = budget.prepare("SELECT ?1")?;
        budget.reserve(budget.remaining())?;
        assert!(matches!(
            budget.prepare("SELECT ?1"),
            Err(Error {
                kind: ErrorKind::Limit,
                ..
            })
        ));
        drop(plan);
        let next = budget.prepare("SELECT ?1")?;
        assert_eq!(next.integer([42])?, 42);
        Ok(())
    }
}

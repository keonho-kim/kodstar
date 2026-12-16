// Purpose: 작업별 SQL statement 재사용과 총 보유 바이트 제한.
// Pattern: Resource Pool.
// Usage: pipeline·설정·resolve가 각 작업의 연결을 빌려 풀을 소유.
// Related: crates/kodstar-core/src/application/analysis/resolve/mod.rs, crates/kodstar-core/src/infrastructure/index/runtime.rs.

use rusqlite::{Connection, Params, Row, Statement, StatementStatus};
use std::cell::{Cell, RefCell};
use std::ops::{Deref, DerefMut};

#[cfg(test)]
mod tests;

struct Entry<'conn> {
    sql: String,
    statement: Statement<'conn>,
    bytes: usize,
}

pub(crate) struct Sql<'conn> {
    connection: &'conn Connection,
    idle: RefCell<Vec<Entry<'conn>>>,
    idle_bytes: Cell<usize>,
    bytes: Cell<usize>,
    limit: usize,
}

pub(crate) struct ReusedStatement<'pool, 'conn> {
    pool: &'pool Sql<'conn>,
    // finish consumes the entry for one-shot queries. Drop returns open cursors.
    entry: Option<Entry<'conn>>,
}

impl<'conn> Sql<'conn> {
    pub(crate) fn new(connection: &'conn Connection) -> rusqlite::Result<Self> {
        let limit = connection.limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH)? as usize;
        Ok(Self {
            connection,
            idle: RefCell::default(),
            idle_bytes: Cell::new(0),
            bytes: Cell::new(0),
            limit,
        })
    }

    pub(crate) fn connection(&self) -> &'conn Connection {
        self.connection
    }

    // The sample excludes evicted plans and active cursors.
    pub(crate) fn visit_idle(&self, mut visit: impl FnMut(&Statement<'_>)) {
        for entry in self.idle.borrow().iter() {
            visit(&entry.statement);
        }
    }

    fn evict_oldest(&self, idle: &mut Vec<Entry<'conn>>) {
        let old = idle.remove(0);
        self.bytes.set(self.bytes.get() - old.bytes);
        self.idle_bytes.set(self.idle_bytes.get() - old.bytes);
    }

    fn try_reserve(&self, idle: &mut Vec<Entry<'conn>>, bytes: usize) -> bool {
        while self.bytes.get().saturating_add(bytes) > self.limit {
            if idle.is_empty() {
                return false;
            }
            self.evict_oldest(idle);
        }
        self.bytes.set(self.bytes.get() + bytes);
        true
    }

    pub(crate) fn cached_prepare(&self, sql: &str) -> rusqlite::Result<ReusedStatement<'_, 'conn>> {
        let mut idle = self.idle.borrow_mut();
        let entry = if let Some(index) = idle.iter().rposition(|entry| entry.sql == sql) {
            let entry = idle.remove(index);
            self.idle_bytes.set(self.idle_bytes.get() - entry.bytes);
            entry
        } else {
            let statement = self.connection.prepare(sql)?;
            let bytes = statement.get_status(StatementStatus::MemUsed) as usize + sql.len();
            if !self.try_reserve(&mut idle, bytes) {
                return Err(too_large());
            }
            Entry {
                sql: sql.into(),
                statement,
                bytes,
            }
        };
        Ok(ReusedStatement {
            pool: self,
            entry: Some(entry),
        })
    }

    fn release(&self, mut entry: Entry<'conn>, completed: bool) -> bool {
        entry.statement.clear_bindings();
        self.bytes.set(self.bytes.get() - entry.bytes);
        entry.bytes =
            entry.statement.get_status(StatementStatus::MemUsed) as usize + entry.sql.capacity();
        // A dropped cursor cannot return an error. Discard it rather than
        // evicting other plans if it has grown beyond the available budget.
        if !completed && self.bytes.get().saturating_add(entry.bytes) > self.limit {
            return true;
        }
        let mut idle = self.idle.borrow_mut();
        if !self.try_reserve(&mut idle, entry.bytes) {
            return false;
        }
        let idle_limit = (self.limit / 4).min(1024 * 1024);
        if entry.bytes > idle_limit {
            self.bytes.set(self.bytes.get() - entry.bytes);
            return true;
        }
        while idle.len() >= 64 || self.idle_bytes.get() + entry.bytes > idle_limit {
            self.evict_oldest(&mut idle);
        }
        self.idle_bytes.set(self.idle_bytes.get() + entry.bytes);
        idle.push(entry);
        true
    }

    pub(crate) fn cached_execute<P: Params>(
        &self,
        sql: &str,
        params: P,
    ) -> rusqlite::Result<usize> {
        let mut statement = self.cached_prepare(sql)?;
        let result = statement.execute(params);
        statement.finish(result)
    }

    pub(crate) fn cached_row<T, P, F>(&self, sql: &str, params: P, map: F) -> rusqlite::Result<T>
    where
        P: Params,
        F: FnOnce(&Row<'_>) -> rusqlite::Result<T>,
    {
        let mut statement = self.cached_prepare(sql)?;
        let result = statement.query_row(params, map);
        statement.finish(result)
    }
}

impl Deref for Sql<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.connection
    }
}

impl<'conn> Deref for ReusedStatement<'_, 'conn> {
    type Target = Statement<'conn>;
    fn deref(&self) -> &Self::Target {
        &self
            .entry
            .as_ref()
            .expect("statement remains owned until drop")
            .statement
    }
}
impl DerefMut for ReusedStatement<'_, '_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self
            .entry
            .as_mut()
            .expect("statement remains owned until drop")
            .statement
    }
}

impl ReusedStatement<'_, '_> {
    fn finish<T>(mut self, result: rusqlite::Result<T>) -> rusqlite::Result<T> {
        let entry = self.entry.take().expect("active statement is owned");
        let released = self.pool.release(entry, true);
        let value = result?;
        if released {
            Ok(value)
        } else {
            Err(too_large())
        }
    }
}

impl Drop for ReusedStatement<'_, '_> {
    fn drop(&mut self) {
        if let Some(entry) = self.entry.take() {
            // A cursor that exceeds the budget is discarded by release.
            self.pool.release(entry, false);
        }
    }
}

fn too_large() -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_TOOBIG),
        Some("prepared lookups exceed their working memory budget".into()),
    )
}
